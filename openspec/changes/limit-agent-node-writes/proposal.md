# Limit each agent to its own node's key annotation

## Why

With `routing.mode: wireguard` the agent publishes its node's public key as an annotation,
through `patch` on `nodes/status`. RBAC cannot limit that permission to one node: an agent,
or anyone holding its token, can patch every node's status. A compromised node could
rewrite another node's key annotation and its `InternalIP` in `status.addresses`, and the
other nodes would then encrypt that node's pod traffic to a key and an address the attacker
controls: redirection and interception of traffic between nodes it has no part in. The
architecture's security notes name this gap and a way to close it. Kubernetes 1.30 puts the
node a pod runs on into the user info of that pod's service account token, and checks
admission policies written in CEL without a webhook, so the API server itself can hold each
agent to its own node.

## What changes

- **An admission policy shipped with plexus.** The chart, and the manifest rendered from it,
  install a ValidatingAdmissionPolicy and its binding that apply only to requests from the
  agent's service account. Such a request may only update a Node, only the Node named by
  its token (`authentication.kubernetes.io/node-name` in the request's user info), only by
  setting the annotation `plexus.andreibadescu.com/wireguard-public-key` to a well-formed
  key, and never change `status.addresses`, the rest of the status, the spec, labels, other
  annotations, finalizers or owner references. A token that names no node is refused.
  Creating or deleting Nodes is refused too, should the agent ever be granted more.
- **`admissionPolicy.enabled`**, on by default, so a cluster whose tokens carry no node
  (Kubernetes before 1.30, or 1.30 and 1.31 with the `ServiceAccountTokenPodNodeInfo` gate
  turned off) can run WireGuard without it, knowingly.
- **Kubernetes 1.30 or newer** is required (the chart's `kubeVersion` and the installation
  guide), for ValidatingAdmissionPolicy in `admissionregistration.k8s.io/v1` and node names
  in pod-bound tokens. 1.29 has been out of support since early 2025.
- **Docs.** The security notes say what the policy protects against and what it does not
  (the node's own key and traffic, the kubelet's own credentials); installation,
  configuration and troubleshooting cover the setting, the version and the policy's denial
  messages. The README's roadmap marks the step done.
- **Folded in.** The BGP reconnect delay gets jitter: each wait is drawn at random between
  half and all of the current step (1, 2, 4, 8, 16, then 30 s), so agents that lost their
  sessions together, for example when a router restarts, do not reconnect in lockstep. The
  docs say that the agent reads its node's pod CIDR when it starts, that Kubernetes changes
  it only when the Node object is deleted and registered again, and that the node's agent
  must then be restarted, after its pods are gone.
- **E2E.** With WireGuard on, a token bound to one node's agent pod publishes that node's
  key, while patching another node's key annotation, any node's `status.addresses`, another
  annotation, a label or a malformed key on its own node is denied by the policy; so is any
  patch with a token of the same service account bound to no node. RBAC alone allows all of
  these, which the test shows first. The real agent puts back its own key after the test
  replaced it.

## Who benefits

Operators running WireGuard who treat a node compromise as something to contain: a taken
node keeps what it already had (its own traffic and key) but can no longer redirect other
nodes' traffic. Readers see how a node-scoped write can be enforced with Kubernetes alone.

## Out of scope

Protection from the node's own kubelet credentials (the NodeRestriction admission plugin
already limits those to the node itself), rotating keys on a schedule, a separate key
publisher, and limiting reads (the agent still lists every Node, which the routes need).
