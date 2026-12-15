# Design: limiting each agent to its own node's key annotation

## The gap

The agent's only write is its WireGuard public key, a node annotation, through `patch` on
`nodes/status` (that subresource takes metadata and status, never the spec). RBAC grants
verbs on resources, optionally by object name, but a DaemonSet's pods share one service
account and its ClusterRole cannot name "the node this pod runs on". So every agent may
patch every node's status, and with it every node's key annotation and `status.addresses`,
which the other nodes use as WireGuard public key and endpoint.

## Choices considered

- **A ValidatingAdmissionPolicy (chosen).** CEL checked by the API server itself: no
  webhook to run, secure and keep available, and no new image. Since Kubernetes 1.30 a
  token bound to a pod also carries the pod's node, and the API server puts it in the
  request's user info as `authentication.kubernetes.io/node-name`. The kubelet requests the
  agent's projected token for its pod, so the name comes from the pod's `spec.nodeName`,
  signed by the API server at issue. The agent cannot mint another token: it has no
  `create` on `serviceaccounts/token`.
- **A separate key publisher per node** with credentials scoped to one node. There is no
  such credential in Kubernetes short of the kubelet's own, and a second component adds an
  image, a protocol and a failure mode.
- **Peer endpoints from a field the agent cannot write.** The key still has to be published
  somewhere the agent writes, so this would move the problem, not remove it.

## The policy

`plexus-agent-nodes`, cluster-scoped, `failurePolicy: Fail`, bound with `validationActions:
[Deny]`:

- **Matches** CREATE, UPDATE and DELETE of `nodes` and `nodes/status`. RBAC only grants the
  agent `patch` on `nodes/status` (an UPDATE), but the policy also covers writes the agent
  would get if someone granted it more.
- **Applies only to the agent**: a match condition on the username
  `system:serviceaccount:NAMESPACE:plexus`. The kubelet, controllers and administrators are
  never evaluated, so the policy cannot break them, and its cost is one string comparison
  for every other node write.
- **Validations**, in order, each with its own message:
  1. the token names a node (one value of `authentication.kubernetes.io/node-name`);
  2. the request is an UPDATE;
  3. the Node is the one the token names (`request.name`);
  4. `status.addresses` is unchanged;
  5. the rest of the status, the spec, labels, finalizers and owner references are
     unchanged;
  6. annotations other than the key annotation are unchanged, none is added or removed;
  7. the key annotation is present and is a base64 X25519 key (43 characters and `=`).
- `managedFields` and `resourceVersion` change with every write and are not compared.
  Validating admission runs after the status strategy has copied the old spec back, so the
  comparison sees the object as it would be stored.

A request that fails a validation gets 403 with the policy's message, for example
`ValidatingAdmissionPolicy 'plexus-agent-nodes' with binding 'plexus-agent-nodes' denied
request: the plexus agent of node plexus-worker may only change that node, not
plexus-worker2`. An expression that cannot be evaluated also denies, since the policy
fails closed.

## What it protects against, and what not

- **Protected:** a compromised agent, or a stolen agent token, can no longer rewrite another
  node's key or any node's addresses. Interception of traffic between other nodes through
  the API is closed.
- **Not protected:** the node itself. Whoever controls a node holds its WireGuard private key
  and sees its own pods' traffic anyway, can change its own key annotation (which only
  affects traffic to that node), and has the kubelet's credentials, which may change that
  node's status, addresses included (the NodeRestriction admission plugin keeps the kubelet
  to its own node). Reads are not limited either: agents list every Node.
- **Version:** Kubernetes 1.30 or newer: ValidatingAdmissionPolicy is GA in 1.30, and node
  information in pod-bound tokens is beta and on by default in 1.30, GA in 1.32. On 1.30 and
  1.31 with `ServiceAccountTokenPodNodeInfo` turned off, tokens name no node and the policy
  refuses every write: the agent cannot publish its key and exits, so its node stays
  `NotReady` with the policy's message in the log. `admissionPolicy.enabled=false` then
  turns the policy off, with the cluster-wide permission back.
- The chart's `kubeVersion` becomes `>=1.30.0-0`: 1.29 has been out of support since
  February 2025, and a manifest that installs a policy needs the API.

## Recovery

The policy holds no state. Deleting it, or upgrading with `admissionPolicy.enabled=false`,
removes it, and the agents keep working with RBAC alone. A key annotation left wrong by
anyone is put back by the node's agent at its next sync, as before.

## Folded in

- **Jitter in the BGP retry delay.** The delay steps stay 1, 2, 4, 8, 16 and 30 s. The wait
  is drawn uniformly between half of the step and the whole step, so the longest wait is
  still 30 s and the first retry comes within a second. The random value is SipHash of a
  fresh `std::hash::RandomState`, whose keys come from the OS, so there is no new
  dependency; the jitter is not a secret, it only spreads reconnections.
- **Pod CIDR changes.** The agent reads its node's pod CIDR once, at start, and builds its
  address pool, its own route, the overlay device's address and the BGP announcement from
  it. Kubernetes never changes `spec.podCIDR` once set; it changes only when the Node object
  is deleted and the node registers again. The docs say to drain the node and restart its
  agent then; an agent that still has leases from the old CIDR refuses to start, as before,
  until those pods are gone.

## Testing

The policy is YAML evaluated by the API server, so the e2e test is where it is proven: in
the WireGuard part, with the WireGuard manifest's ClusterRole, which allows `patch` on
`nodes/status` for every node, as `kubectl auth can-i` shows. The test asks for tokens of
the agent's service account with `kubectl create token`: one bound to the agent pod on
`plexus-worker` (the node is filled in by the API server from the pod), one bound to no
object. It then patches with them, from a kubeconfig without the administrator's
certificate, and checks the API's answer and the Node afterwards. The chart's rendering is
checked with `helm template`.
