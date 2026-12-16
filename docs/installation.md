# Installing plexus

## Requirements

- **Kubernetes 1.30 or newer** with a CNI 1.0 runtime (containerd 1.7+, containerd 2.x or
  CRI-O) and no other CNI installed. The chart installs an admission policy that needs
  1.30 (see [encrypting traffic](#encrypting-traffic-between-nodes)).
- **Pod CIDRs allocated to nodes** by kube-controller-manager (`--allocate-node-cidrs` with a
  `--cluster-cidr`, which `kubeadm init --pod-network-cidr` and kind set up).
- **kube-proxy** for Services, or plexus balancing them itself (`services.enabled`, which
  also needs cgroup v2; see [without kube-proxy](#without-kube-proxy)).
- **Nodes on one L2 network**, so a node can reach another node's pod CIDR through that
  node's address, or the [Geneve overlay](#nodes-on-different-networks) or
  [WireGuard](#encrypting-traffic-between-nodes) for networks that do not carry pod
  addresses. Linux nodes with nftables and IPv4 forwarding enabled.
- **IPv4, or dual stack** with IPv6 forwarding enabled too ([dual stack](#dual-stack)).
  IPv6-only clusters are not supported.
- **Routers that speak BGP**, only to [route pod addresses](#routing-pod-addresses-with-bgp)
  and Service addresses outside the cluster (`bgp.enabled`).
- **Linux 6.6 or newer and the BPF file system at `/sys/fs/bpf`** for network policy and the
  flow observer. systemd mounts it on common distributions; kind nodes need the host's (see
  below). Without them, an agent with `policy.enabled` (the default) exits and its node stays
  `NotReady`. With `policy.enabled=false`, older kernels network pods as usual and the agent
  reports the observer unavailable.

Tested on kind (Kubernetes 1.37, containerd 2.3) on arm64 and amd64.

## kubectl

```sh
kubectl apply -f https://github.com/andreibadescu/plexus/releases/latest/download/plexus.yaml
kubectl -n kube-system rollout status ds/plexus-agent
kubectl get nodes   # Ready once their agent runs
```

The manifest's image is pinned by digest. It assumes the cluster CIDR `10.244.0.0/16`; for
another CIDR download it and change `PLEXUS_CLUSTER_CIDR`, or use Helm.

## Helm

```sh
helm install plexus oci://ghcr.io/andreibadescu/charts/plexus \
  --namespace kube-system --set clusterCIDR=10.244.0.0/16
```

Every setting and its default: [configuration.md](configuration.md), or
`helm show values oci://ghcr.io/andreibadescu/charts/plexus`. The chart validates values
against a schema, so a typo fails the install instead of being ignored.

Check every node with the [CLI](cli.md): `plexus status`.

## Without kube-proxy

With `services.enabled=true`, plexus balances Services in eBPF: cluster IPs where pods and
the node's own processes connect, NodePorts, external IPs and load-balancer IPs on the node's
interfaces ([how](architecture.md#services)). Since nothing balances the `kubernetes` Service
before the agents run, give them the API server's address:

```sh
helm install plexus oci://ghcr.io/andreibadescu/charts/plexus --namespace kube-system \
  --set clusterCIDR=10.244.0.0/16 --set services.enabled=true \
  --set apiServer.host=<control plane address or name> --set apiServer.port=6443
```

Create new clusters without kube-proxy (`kubeadm init --skip-phases=addon/kube-proxy`, or
`kubeProxyMode: none` in a kind configuration). On an existing cluster, install or upgrade
plexus with these settings first; its programs take over at once, since they translate a
connection before kube-proxy's rules see it. Then delete the `kube-proxy` DaemonSet and
remove its rules on each node (`kube-proxy --cleanup`, or reboot). Nodes stay `NotReady`
until their agent has written the Service maps.

What is not covered yet: SCTP Services, session affinity, topology hints, health-check node
ports and `loadBalancerSourceRanges` (such Services' load-balancer addresses are not served).
Keep kube-proxy if you need them.

Kubernetes conformance runs with `services.enabled` fail the session-affinity tests, for
cluster IPs and NodePorts, since session affinity is not implemented. Run conformance with
kube-proxy, or skip them with the pattern `session affinity` (`--ginkgo.skip` for the e2e test
binary, `--e2e-skip` for Sonobuoy).

## Nodes on different networks

When the nodes sit in different subnets, or the network between them drops packets with
addresses it did not assign (common in clouds without routes for the pod CIDRs), carry pod
traffic in Geneve between the nodes' `InternalIP`s
([how](architecture.md#the-geneve-overlay)):

```sh
helm install plexus oci://ghcr.io/andreibadescu/charts/plexus --namespace kube-system \
  --set clusterCIDR=10.244.0.0/16 --set routing.mode=geneve
```

- Open UDP 6081 (`routing.genevePort`) between the nodes' `InternalIP`s. Each node accepts it
  from those addresses only.
- The kernel needs the `geneve` module (Linux 5.18 or later; plexus needs 6.6 for its eBPF
  programs anyway). An agent that cannot create its `plexus-geneve` device exits with the
  reason, and its node stays `NotReady`.
- Pods get an MTU 36 bytes below the node interface's unless `mtu` is set.
- Remote pods see the node's own connections (probes, the API server calling webhooks,
  masqueraded NodePort traffic) from the first address of the node's pod CIDR, not its
  `InternalIP`; see [network policy](network-policy.md#limits).

Switching an existing cluster between `native` and `geneve` rolls the agents one node at a
time; until every node has switched, nodes in different modes cannot reach each other's pods
on a network that drops pod addresses. Switch in a maintenance window, and recreate pods
afterwards so they get the new MTU.

## Encrypting traffic between nodes

To encrypt pod traffic between nodes, on any network, carry it in WireGuard between the nodes'
`InternalIP`s ([how](architecture.md#wireguard-encryption)):

```sh
helm install plexus oci://ghcr.io/andreibadescu/charts/plexus --namespace kube-system \
  --set clusterCIDR=10.244.0.0/16 --set routing.mode=wireguard
```

- Open UDP 51871 (`routing.wireguardPort`) between the nodes' `InternalIP`s.
- The kernel needs the `wireguard` module (in Linux since 5.6). An agent that cannot create its
  `plexus-wg` device, or publish its public key, exits with the reason, and its node stays
  `NotReady`.
- The chart lets the agent patch `nodes/status` to publish its key as the annotation
  `plexus.andreibadescu.com/wireguard-public-key`. Each node's private key stays in
  `/var/lib/plexus/wireguard.key` on that node.
- RBAC lets that permission reach every node, so the chart also installs the admission
  policy `plexus-agent-nodes`: each agent may set only its own node's key annotation, never
  another node's or any node's addresses, which could redirect other nodes' traffic
  ([security](architecture.md#security)). It reads the node from the agent pod's token,
  which Kubernetes 1.30 and newer fill in (the `ServiceAccountTokenPodNodeInfo` feature,
  GA in 1.32). Where tokens carry no node, the agents cannot publish their keys and exit
  with the policy's message; `--set admissionPolicy.enabled=false` then runs without it.
- Pods get an MTU 60 bytes below the node interface's unless `mtu` is set, and remote pods see
  the node's own connections from the first address of the node's pod CIDR, as with Geneve.
- Traffic between node addresses (host-network pods, the kubelet, the API server) is not
  encrypted.

Switching works as between `native` and `geneve`: in a maintenance window, recreating pods
afterwards.

## Routing pod addresses with BGP

To let the network route pod addresses, so machines outside the cluster reach pods directly,
have every node announce its pod CIDR to your routers over BGP
([how](architecture.md#bgp)):

```sh
helm install plexus oci://ghcr.io/andreibadescu/charts/plexus --namespace kube-system \
  --set clusterCIDR=10.244.0.0/16 --set bgp.enabled=true --set bgp.asn=64513 \
  --set bgp.peers[0].address=192.0.2.1 --set bgp.peers[0].asn=64512
```

- Each agent connects to every peer on TCP 179 (or the peer's `port`) from its node and
  listens on no port. Configure the routers to accept the nodes: a passive neighbour per
  node, or a dynamic-neighbour range covering the node addresses. For FRR:

  ```text
  router bgp 64512
   neighbor nodes peer-group
   neighbor nodes remote-as 64513
   neighbor nodes passive
   neighbor 192.0.2.11 peer-group nodes
   neighbor 192.0.2.12 peer-group nodes
  ```

  FRR's dynamic neighbours (`bgp listen range 192.0.2.0/24 peer-group nodes`) work too, but
  FRR refuses a restarted agent's new session until the restart time ends (120 s). The
  route is kept until then, then withdrawn until the agent's next retry, which is at most
  30 s later. Neighbours listed one by one come back at once.

- Accept from each node only a prefix inside the cluster CIDR, of the node's pod CIDR size,
  and at most one; sessions are not authenticated (no TCP MD5 or TCP-AO).
- Graceful restart keeps a node's route at routers that support it while its agent
  restarts. A node removed for good keeps its route there for up to 120 s.
- With the routers carrying pod addresses, `masquerade=false` lets pods reach the outside
  with their own addresses.
- `plexus bgp` shows every session. A session that is down never makes a node `NotReady`.

### Service addresses and per-rack routers

To have the routers carry Service external IPs and load-balancer IPs too, name the blocks
they come from; to have each rack's nodes peer only with that rack's routers, give the peers
a node selector:

```sh
helm upgrade plexus oci://ghcr.io/andreibadescu/charts/plexus -n kube-system --reuse-values \
  --set 'bgp.serviceIPs={198.51.100.0/24}' \
  --set bgp.peers[0].nodeSelector.rack=a
kubectl label node node-1 node-2 rack=a
```

- Each node announces a Service address as a /32 while it serves it with a backend: every
  node with `externalTrafficPolicy: Cluster`, only the nodes with a backend of their own with
  `Local`. Let the routers spread traffic over the nodes with multipath, and accept from the
  nodes only /32s inside the same blocks. For FRR, in the neighbours' address family:

  ```text
  router bgp 64512
   address-family ipv4 unicast
    maximum-paths 16
    neighbor nodes prefix-list from-nodes in
   exit-address-family
  !
  ip prefix-list from-nodes permit 10.244.0.0/16 ge 24 le 24
  ip prefix-list from-nodes permit 198.51.100.0/24 ge 32
  ```

- plexus announces load-balancer IPs but does not assign them: something else writes them
  into the Services' `status.loadBalancer`, a load-balancer IP allocator or an operator.
- A node that loses the labels a peer selects ends that session with a cease, and the router
  withdraws the node's routes at once.

## Dual stack

In a dual-stack cluster every node has an IPv4 and an IPv6 pod CIDR, and plexus gives every
pod an address from each. Give `clusterCIDR` both CIDRs, as the controller manager's
`--cluster-cidr` has them. Network policy and the flow observer cover both families. plexus'
Service balancing covers IPv4 only for now, so it must stay off and kube-proxy balances the
Services:

```sh
helm install plexus oci://ghcr.io/andreibadescu/charts/plexus -n kube-system \
  --set 'clusterCIDR=10.244.0.0/16\,fd00:10:244::/56'
```

(Helm splits `--set` values at commas, hence the backslash; a values file needs none.)

- Every node needs an IPv6 pod CIDR inside the IPv6 cluster CIDR (kube-controller-manager
  with both CIDRs in `--cluster-cidr`); an agent waits for its node's, and the node stays
  `NotReady` meanwhile.
- With native routing every node also needs an IPv6 `InternalIP` on the same network as the
  others; Geneve and WireGuard carry IPv6 between the nodes' IPv4 addresses.
- `net.ipv6.conf.all.forwarding=1` on every node, which dual-stack Kubernetes requires too.
- IPv6 pod traffic leaving the IPv6 cluster CIDR is masqueraded to the node's IPv6 address
  with `masquerade` on. With a globally routed IPv6 pod CIDR and routers that know it, turn
  `masquerade` off; BGP announces only the IPv4 pod CIDRs so far.
- With Geneve or WireGuard, the node interface's MTU must leave the device at least 1280
  bytes, which IPv6 needs: 1316 for Geneve, 1340 for WireGuard. An agent whose device would
  get less stops, naming both MTUs, and its node stays `NotReady`.
- Upgrade the `plexus` CLI with the agents: earlier versions cannot read IPv6 flows.

On kind, use `ipFamily: dual` with `podSubnet: 10.244.0.0/16,fd00:10:244::/56` and
`serviceSubnet: 10.96.0.0/16,fd00:10:96::/112`, and keep kube-proxy.

## Try it on kind

```sh
cat > kind.yaml <<'YAML'
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
networking:
  disableDefaultCNI: true
  podSubnet: 10.244.0.0/16
# kind nodes have no BPF file system of their own; they share the host's.
nodes:
  - {role: control-plane, extraMounts: [{hostPath: /sys/fs/bpf, containerPath: /sys/fs/bpf}]}
  - {role: worker, extraMounts: [{hostPath: /sys/fs/bpf, containerPath: /sys/fs/bpf}]}
  - {role: worker, extraMounts: [{hostPath: /sys/fs/bpf, containerPath: /sys/fs/bpf}]}
YAML
kind create cluster --config kind.yaml
kubectl apply -f https://github.com/andreibadescu/plexus/releases/latest/download/plexus.yaml
# Without kube-proxy: add "kubeProxyMode: none" under networking, and install with Helm and
# --set services.enabled=true --set apiServer.host=kind-control-plane --set apiServer.port=6443
kubectl wait --for=condition=Ready nodes --all --timeout=3m
kubectl run web --image=nginx --port=80 && kubectl expose pod web
kubectl run client --rm -it --image=busybox -- wget -qO- http://web
```

## Verify what you install

Images and charts are signed with [cosign](https://docs.sigstore.dev) by the release workflow
(keyless, no long-lived keys):

```sh
cosign verify ghcr.io/andreibadescu/plexus:0.3.0 \
  --certificate-identity-regexp '^https://github.com/andreibadescu/plexus/\.github/workflows/release\.yml@refs/tags/v' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

Each architecture's image carries a signed CycloneDX SBOM, attested to that image's own
digest rather than to the multi-architecture tag. Release notes after 0.3.0 list both; or
look one up in the tag and verify its SBOM:

```sh
digest=$(docker buildx imagetools inspect ghcr.io/andreibadescu/plexus:0.3.0 --format \
  '{{range .Manifest.Manifests}}{{if eq .Platform.Architecture "amd64"}}{{.Digest}}{{end}}{{end}}')
cosign verify-attestation --type cyclonedx "ghcr.io/andreibadescu/plexus@$digest" \
  --certificate-identity-regexp '^https://github.com/andreibadescu/plexus/\.github/workflows/release\.yml@refs/tags/v' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

Use `arm64` for the other architecture. The same SBOMs are attached to each release as
`plexus-VERSION-ARCH.cdx.json`.

Each release also lists `SHA256SUMS` for its files.

## Upgrade

`helm upgrade` or `kubectl apply` with the new manifest. Agents roll one node at a time.
Running pods keep their addresses: the agent keeps them in `/var/lib/plexus/ipam.json` on
the node. Network policies stay enforced, and Services balanced, while an agent is replaced:
the programs and their maps are pinned in the BPF file system, and the new agent swaps in its
programs atomically.

## Uninstall

```sh
helm uninstall plexus -n kube-system   # or: kubectl delete -f plexus.yaml
```

The plugin and its configuration stay on the nodes, so existing pods keep working until they
are replaced, and so do the pinned policy and Service programs. A cluster without kube-proxy
needs another Service proxy before plexus goes. To remove plexus
from a node completely, after its pods are gone, run on it:

```sh
rm -f /etc/cni/net.d/05-plexus.conflist /opt/cni/bin/plexus
rm -rf /var/lib/plexus /var/run/plexus /sys/fs/bpf/plexus
nft delete table ip plexus
nft delete table ip6 plexus # with routing.mode=geneve
ip route flush proto 112
ip link del plexus-geneve   # with routing.mode=geneve
ip link del plexus-wg       # with routing.mode=wireguard
```
