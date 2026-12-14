<!-- markdownlint-disable-file MD041 -- GitHub shows the release title above these notes. -->
<!-- Template for scripts/release: the @NAMES@ are replaced. -->
## Install

```sh
kubectl apply -f https://github.com/@REPOSITORY@/releases/download/v@VERSION@/plexus.yaml
```

```sh
helm install plexus oci://@CHARTS@/plexus --version @VERSION@ \
  --namespace kube-system --set clusterCIDR=10.244.0.0/16
```

Image: `@IMAGE@:@VERSION@` (`@DIGEST@`), linux/amd64 and linux/arm64.

## Verify

```sh
cosign verify @IMAGE@@@DIGEST@ \
  --certificate-identity-regexp '^https://github.com/@REPOSITORY@/\.github/workflows/release\.yml@refs/tags/v' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

Each image carries a signed CycloneDX SBOM (`cosign verify-attestation --type cyclonedx`);
`SHA256SUMS` covers the files below.

Documentation: <https://github.com/@REPOSITORY@/tree/v@VERSION@/docs>
