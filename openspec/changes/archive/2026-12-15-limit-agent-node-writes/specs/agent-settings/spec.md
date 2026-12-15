# Agent settings

## ADDED Requirements

### Requirement: Admission policy setting

The chart and the manifest SHALL install a ValidatingAdmissionPolicy and its binding that
apply only to the agent's service account, unless `admissionPolicy.enabled` is false.

#### Scenario: The chart ships the admission policy

- **WHEN** the chart is rendered with its defaults, in another namespace, with
  `admissionPolicy.enabled=false` and with `admissionPolicy.enabled=yes`
- **THEN** the defaults render the policy and its binding matching
  `system:serviceaccount:kube-system:plexus`, the second matches that namespace's service
  account, the third renders neither, and the last fails with a schema error

### Requirement: Agents write only their own node's key

The policy SHALL let the agent's requests only update the Node its token is bound to, and
on it only set the annotation `plexus.andreibadescu.com/wireguard-public-key` to a
well-formed key, never `status.addresses` or any other part of a Node. It SHALL refuse
tokens bound to no node, and SHALL NOT affect other users' requests.

#### Scenario: An agent publishes its own node's key

- **WHEN** a token bound to the agent pod on one node sets that node's key annotation to
  another key
- **THEN** the API accepts it, and the node's agent then puts its own key back

#### Scenario: An agent cannot change another node's key

- **WHEN** the same token sets another node's key annotation, although RBAC allows it
- **THEN** the API refuses it with the policy's message naming both nodes, and the other
  node's key is unchanged

#### Scenario: An agent cannot change node addresses

- **WHEN** the same token replaces `status.addresses` of its own node and of another node
- **THEN** the API refuses both with the policy's message, and the addresses are unchanged

#### Scenario: An agent cannot change anything else on its node

- **WHEN** the same token adds another annotation, adds a label through `nodes/status`, or
  sets a malformed key on its own node
- **THEN** the API refuses each with the policy's message for it, and the node is unchanged

#### Scenario: A token bound to no node is refused

- **WHEN** a token of the agent's service account bound to no object sets any node's key
  annotation
- **THEN** the API refuses it with the policy's message that the token names no node
