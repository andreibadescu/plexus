<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: limit each agent to its own node's key annotation

## 1. Chart

- [ ] 1.1 `admission.yaml`: ValidatingAdmissionPolicy `plexus-agent-nodes` and its binding; `admissionPolicy.enabled` in values and schema; `kubeVersion` `>=1.30.0-0`; RBAC comment; manifest rendered again

## 2. Agent

- [ ] 2.1 `bgp.rs`: retry waits drawn between half the step and the step; unit tests

## 3. Docs and checks

- [ ] 3.1 Docs: architecture (security notes, addresses with pod CIDR changes, BGP retries), installation (Kubernetes 1.30, policy), configuration, troubleshooting (policy denials, pod CIDR changes), README
- [ ] 3.2 E2E: RBAC allows every node; own key accepted and put back by the agent; another node's key, addresses, another annotation, a label and a malformed key refused; a token bound to no node refused

## Evidence
