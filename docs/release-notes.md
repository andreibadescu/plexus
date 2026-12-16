<!-- markdownlint-disable-file MD041 -- GitHub shows the release title above these notes. -->
<!-- Template for scripts/release-notes, which replaces each name between at signs. -->
## Install

```sh
kubectl apply -f https://github.com/@REPOSITORY@/releases/download/v@VERSION@/plexus.yaml
```

```sh
helm install plexus oci://@CHARTS@/plexus --version @VERSION@ \
  --namespace kube-system --set clusterCIDR=10.244.0.0/16
```

Image: `@IMAGE@:@VERSION@` (`@DIGEST@`), linux/amd64 and linux/arm64.

The `plexus` CLI (status, endpoints, routes, flows):

```sh
os=$(uname -s | tr '[:upper:]' '[:lower:]'); arch=$(uname -m | sed 's/x86_64/amd64/; s/aarch64/arm64/')
curl -fsSLo plexus "https://github.com/@REPOSITORY@/releases/download/v@VERSION@/plexus-$os-$arch"
chmod +x plexus && sudo mv plexus /usr/local/bin/
```

## Verify

```sh
cosign verify @IMAGE@@@DIGEST@ \
  --certificate-identity-regexp '^https://github.com/@REPOSITORY@/\.github/workflows/release\.yml@refs/tags/v' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

Each architecture's image carries a signed CycloneDX SBOM, attested to that image's digest:

| Platform | Image |
| --- | --- |
| linux/amd64 | `@IMAGE@@@DIGEST_AMD64@` |
| linux/arm64 | `@IMAGE@@@DIGEST_ARM64@` |

```sh
cosign verify-attestation --type cyclonedx @IMAGE@@@DIGEST_AMD64@ \
  --certificate-identity-regexp '^https://github.com/@REPOSITORY@/\.github/workflows/release\.yml@refs/tags/v' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

For arm64 use its digest. Each CLI binary has a cosign bundle
(`cosign verify-blob --bundle plexus-linux-amd64.sigstore.json`), and `SHA256SUMS` covers the
files below.

Documentation: <https://github.com/@REPOSITORY@/tree/v@VERSION@/docs>
