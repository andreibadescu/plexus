# Installing plexus

## Requirements

- **Kubernetes 1.29 or newer** with a CNI 1.0 runtime (containerd 1.7+, containerd 2.x or
  CRI-O) and no other CNI installed.
- **Pod CIDRs allocated to nodes** by kube-controller-manager (`--allocate-node-cidrs` with a
  `--cluster-cidr`, which `kubeadm init --pod-network-cidr` and kind set up).
- **kube-proxy** for Services (plexus does not replace it yet).
- **Nodes on one L2 network**, so a node can reach another node's pod CIDR through that
  node's address (no overlay yet). Linux nodes with nftables and IPv4 forwarding enabled.
- IPv4 only for now.
- **Linux 6.6 or newer** for the flow observer (`plexus observe`). On older kernels pods are
  networked as usual and the agent reports the observer unavailable.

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

## Try it on kind

```sh
cat > kind.yaml <<'YAML'
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
networking:
  disableDefaultCNI: true
  podSubnet: 10.244.0.0/16
nodes: [{role: control-plane}, {role: worker}, {role: worker}]
YAML
kind create cluster --config kind.yaml
kubectl apply -f https://github.com/andreibadescu/plexus/releases/latest/download/plexus.yaml
kubectl wait --for=condition=Ready nodes --all --timeout=3m
kubectl run web --image=nginx --port=80 && kubectl expose pod web
kubectl run client --rm -it --image=busybox -- wget -qO- http://web
```

## Verify what you install

Images and charts are signed with [cosign](https://docs.sigstore.dev) by the release workflow
(keyless, no long-lived keys), and each image carries a signed CycloneDX SBOM:

```sh
cosign verify ghcr.io/andreibadescu/plexus:0.2.0 \
  --certificate-identity-regexp '^https://github.com/andreibadescu/plexus/\.github/workflows/release\.yml@refs/tags/v' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
cosign verify-attestation --type cyclonedx ghcr.io/andreibadescu/plexus:0.2.0 \
  --certificate-identity-regexp '^https://github.com/andreibadescu/plexus/' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

Each release also lists `SHA256SUMS` for its files.

## Upgrade

`helm upgrade` or `kubectl apply` with the new manifest. Agents roll one node at a time.
Running pods keep their addresses: the agent keeps them in `/var/lib/plexus/ipam.json` on
the node.

## Uninstall

```sh
helm uninstall plexus -n kube-system   # or: kubectl delete -f plexus.yaml
```

The plugin and its configuration stay on the nodes, so existing pods keep working until they
are replaced. To remove plexus from a node completely, after its pods are gone, run on it:

```sh
rm -f /etc/cni/net.d/05-plexus.conflist /opt/cni/bin/plexus
rm -rf /var/lib/plexus /var/run/plexus
nft delete table ip plexus
ip route flush proto 112
```
