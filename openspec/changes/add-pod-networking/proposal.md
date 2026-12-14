# Add pod networking

## Why

The cluster from `bootstrap` has no CNI, so its nodes stay `NotReady` and no pod can start.
This change makes plexus a working CNI: pods get addresses, reach each other on the same node
and across nodes, use Services and DNS, and reach the outside world.

## What changes

- **`plexus-agent`**, a DaemonSet on every node: hands out pod addresses from the node's pod
  CIDR and keeps them on disk, answers the plugin over a unix socket, routes each other
  node's pod CIDR via that node, masquerades traffic leaving the cluster CIDR, and installs
  the plugin binary and CNI configuration (which makes the node `Ready`).
- **`plexus-cni`** gains ADD, DEL, CHECK, STATUS and GC: a veth pair per pod, the pod side
  with a /32 address and a link-local gateway, the host side routed. No bridge, no overlay.
- **`plexus-api`**, the small JSON protocol between the two.
- **A container image and a manifest** (`Dockerfile`, `deploy/kubernetes/plexus.yaml`).
- **`scripts/e2e`**: builds the image, loads it into the test cluster and checks every
  scenario below on three nodes.
- The bootstrap review's follow-ups: image loading in one remote shell with a private temp
  file, the VM's `/Users` check, and a binary test for the unsupported-version exit status.

## Who benefits

Anyone running the cluster: it works end to end. Readers see a CNI's moving parts in about
2,000 lines of Rust.

## Out of scope

IPv6, hostPort (`portmap`), overlays, NetworkPolicy, replacing kube-proxy, eBPF, Helm, CI and
published images. Those are later milestones.
