# cni-plugin delta

## ADDED Requirements

### Requirement: Dual-stack ADD result

With an IPv6 address from the agent, ADD SHALL wire it in the pod and list it in the CNI
result after the IPv4 address, with gateway `fe80::1` and an IPv6 default route.

#### Scenario: The ADD result lists both families

- **WHEN** ADD gets an IPv4 and an IPv6 address from the agent
- **THEN** the result lists the IPv4 /32 with gateway `169.254.1.1` and the IPv6 /128 with
  gateway `fe80::1` on the pod interface, and default routes `0.0.0.0/0` and `::/0`
