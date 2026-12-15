# Network policy

## MODIFIED Requirements

### Requirement: Egress through Services

For a pod isolated for egress, a connection to a Service's cluster IP and port SHALL be
allowed when the pod's egress rules allow every ready backend of that port, or the backend is
the pod itself. With plexus balancing Services, the connection reaches the policy with the
address of the backend it was sent to, and SHALL be judged on that backend.

#### Scenario: Egress through a Service follows its backends

- **WHEN** client-a allows egress to the cluster DNS pods on port 53 and to server-b's pods on
  TCP 8080
- **THEN** client-a reaches `server-b.plexus-e2e:8080` by name, and neither
  `server-a.plexus-e2e:8080` nor server-a's address

#### Scenario: Service backends decide the verdict

- **WHEN** the rules allow every backend of a Service port, only some of them, or the only
  backend is the pod itself
- **THEN** the Service port is allowed in the first and last case and refused in the second
