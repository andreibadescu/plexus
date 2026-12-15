<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: limit each agent to its own node's key annotation

## 1. Chart

- [x] 1.1 `admission.yaml`: ValidatingAdmissionPolicy `plexus-agent-nodes` and its binding; `admissionPolicy.enabled` in values and schema; `kubeVersion` `>=1.30.0-0`; RBAC comment; manifest rendered again

## 2. Agent

- [x] 2.1 `bgp.rs`: retry waits drawn between half the step and the step; unit tests

## 3. Docs and checks

- [x] 3.1 Docs: architecture (security notes, addresses with pod CIDR changes, BGP retries), installation (Kubernetes 1.30, policy), configuration, troubleshooting (policy denials, pod CIDR changes), README
- [x] 3.2 E2E: RBAC allows every node; own key accepted and put back by the agent; another node's key, addresses, another annotation, a label and a malformed key refused; a token bound to no node refused

## Evidence

- PASS | Retry delays are spread | cargo test on 62aec14: retry_delays_are_spread | for the steps 1, 2, 4, 8, 16 and 30 s the smallest random value gives exactly half the step, half the step in nanoseconds gives exactly the step, and u64::MAX stays between them; 100 draws for the 30 s step all lie between 15 and 30 s and more than 90 of them differ
- PASS | The chart ships the admission policy | scripts/manifest --stdout on 62aec14 | defaults: a ValidatingAdmissionPolicy and a ValidatingAdmissionPolicyBinding, matching request.userInfo.username == 'system:serviceaccount:kube-system:plexus'; --namespace net: both, matching 'system:serviceaccount:net:plexus'; admissionPolicy.enabled=false: neither; admissionPolicy.enabled set to the string "yes": "at '/admissionPolicy/enabled': got string, want boolean"
- PASS | An agent publishes its own node's key | scripts/e2e --fresh in a new kind cluster on the code of 62aec14 (kind v1.37.0, 98 of 98 checks) | with routing.mode=wireguard, a token bound to plexus-worker's agent pod set plexus-worker's key annotation to AAAAAAAA… straight through the API: HTTP 200; plexus-worker's agent put back its own key UMCOwCTU…, and client-b (plexus-worker2) reached web-1 (plexus-worker)
- PASS | An agent cannot change another node's key | scripts/e2e --fresh in a new kind cluster on the code of 62aec14 (kind v1.37.0, 98 of 98 checks) | kubectl auth can-i patch nodes --subresource status as system:serviceaccount:kube-system:plexus: yes; the token bound to plexus-worker's agent pod setting plexus-worker2's key annotation was denied by ValidatingAdmissionPolicy 'plexus-agent-nodes' with "the plexus agent of node plexus-worker may only change that node, not plexus-worker2"; plexus-worker2's key stayed 8/5ezUm/…
- PASS | An agent cannot change node addresses | scripts/e2e --fresh in a new kind cluster on the code of 62aec14 (kind v1.37.0, 98 of 98 checks) | the same token replacing status.addresses with InternalIP 172.18.0.99: on plexus-worker denied with "the plexus agent may not change status.addresses", on plexus-worker2 with "the plexus agent of node plexus-worker may only change that node, not plexus-worker2"; the InternalIPs stayed 172.18.0.4 and 172.18.0.3
- PASS | An agent cannot change anything else on its node | scripts/e2e --fresh in a new kind cluster on the code of 62aec14 (kind v1.37.0, 98 of 98 checks) | the same token on plexus-worker: the annotation plexus.dev/e2e denied with "the plexus agent may change only the annotation plexus.andreibadescu.com/wireguard-public-key, not other annotations"; the label plexus.dev/e2e through nodes/status denied with the message naming the node's status, spec, labels; the key "not-a-key" denied with "the annotation plexus.andreibadescu.com/wireguard-public-key must hold a WireGuard public key in base64"; plexus-worker kept no such annotation or label and its own key
- PASS | A token bound to no node is refused | scripts/e2e --fresh in a new kind cluster on the code of 62aec14 (kind v1.37.0, 98 of 98 checks) | a token of system:serviceaccount:kube-system:plexus bound to no object setting plexus-worker's key annotation was denied with "the plexus agent's token names no node; it must be the token of the agent's pod, on Kubern…"; plexus-worker's key unchanged
