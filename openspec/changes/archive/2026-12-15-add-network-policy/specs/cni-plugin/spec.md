# CNI plugin

## ADDED Requirements

### Requirement: ADD waits for the pod's datapath

After wiring a pod, ADD SHALL ask the agent to attach the datapath to the pod's interface and
SHALL succeed only once the agent confirms. When the agent cannot, ADD SHALL undo the
wiring, free the address and ask the runtime to retry.

#### Scenario: ADD fails until the datapath is attached

- **WHEN** ADD runs on a node for a pod the Kubernetes API does not know, so the agent cannot
  compute its rules
- **THEN** ADD prints CNI error code 11, and the node keeps no interface and no address for it
