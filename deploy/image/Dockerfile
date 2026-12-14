# The plexus image: the node agent and the CNI plugin it installs on each node.
# The binaries are built beforehand in the dev container (scripts/image) as static musl
# executables; the build context holds only this file and the two binaries. Alpine keeps the
# image small with few packages; nftables is the one the agent needs.
FROM alpine:3.25.0@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc
RUN apk add --no-cache nftables=1.1.7-r1
COPY plexus-agent plexus-cni /usr/local/bin/
LABEL org.opencontainers.image.title="plexus" \
      org.opencontainers.image.description="Kubernetes CNI in Rust" \
      org.opencontainers.image.source="https://github.com/andreibadescu/plexus" \
      org.opencontainers.image.licenses="Apache-2.0"
# Non-root by default. The DaemonSet runs the agent as root (runAsUser: 0), because it writes
# the node's CNI directories, with every capability dropped except NET_ADMIN.
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/plexus-agent"]
