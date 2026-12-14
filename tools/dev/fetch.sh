#!/bin/sh
# Download the pinned tool releases for this architecture and verify each SHA-256.
set -eu
case $(dpkg --print-architecture) in
    arm64)
        deny=aarch64-unknown-linux-musl
        deny_sum=7058ed596d0c395c793f8b9da2a5f9c1701bcf80988bead0e3774b30fc15b68d
        trivy=ARM64
        trivy_sum=fd74c0251b136a68532f1cdbe38c3a52c2da1b4f11b0b81f643babfbc36ca595
        rtk=aarch64-unknown-linux-musl
        rtk_sum=82c3f2e3e60dc11f7e2c55656ca262fd52108ebe521f5cd3cae90c6a17691dc9
        hadolint=arm64
        hadolint_sum=1456de767eff1cdd566a4a2f73d600f98d9f7af7e010212de98b40a02e02802e
        node=arm64
        node_sum=99064162db575e6a4cf77a6c34ea278b41d535808078766ec6ebd833915e872b
        kubelinter=linux_arm64
        kubelinter_sum=9c39d35252e0dcafb16b26197b9e93ba578e44eb402c3c6660fc94e08f94094f
        kubeconform=arm64
        kubeconform_sum=1f53fc8e81258197a35e8603054162a5af1de8c5af13746c71ab680d9534ed87 ;;
    amd64)
        deny=x86_64-unknown-linux-musl
        deny_sum=f035cdae94653ba549241b4ef9e442b35649e9f7f5c1ee462381571763a9ff8c
        trivy=64bit
        trivy_sum=c9504e6ff8184b91e8e7266c84ad8538f76347f1e5488e07cb083855883cd9a6
        rtk=x86_64-unknown-linux-musl
        rtk_sum=cdef84131115926a1a9c42aa4ec24cdadfac430d757f90424d3c07876aa83163
        hadolint=x86_64
        hadolint_sum=a61d39d96e6567f80066a978f37374116392ebae7024f1e09130eb1c96402244
        node=x64
        node_sum=9d71dc178e15eb59247e7acfc863b1ad501d0c8feffbec81ff775d43cfb0e8f1
        kubelinter=linux
        kubelinter_sum=618d299a3e2839c8ca9d86fce0db617be0fba41f0fecbbbfb7fbf1c04299fae1
        kubeconform=amd64
        kubeconform_sum=9bc2bffbf71f261128533edaf912153948b7ff238f9a531ae6d34466ec287883 ;;
    *) echo 'Unsupported architecture' >&2; exit 1 ;;
esac

get() {
    curl -fsSL --proto '=https' --tlsv1.2 -o "$1" "$2"
    printf '%s  %s\n' "$3" "$1" | sha256sum -c --quiet -
}

mkdir -p /out/bin /out/node
cd /tmp
get deny.tgz "https://github.com/EmbarkStudios/cargo-deny/releases/download/0.22.3/cargo-deny-0.22.3-$deny.tar.gz" "$deny_sum"
tar -xzf deny.tgz --strip-components=1 -C /out/bin "cargo-deny-0.22.3-$deny/cargo-deny"
get trivy.tgz "https://github.com/aquasecurity/trivy/releases/download/v0.77.0/trivy_0.77.0_Linux-$trivy.tar.gz" "$trivy_sum"
tar -xzf trivy.tgz -C /out/bin trivy
get rtk.tgz "https://github.com/rtk-ai/rtk/releases/download/v1.3.0/rtk-$rtk.tar.gz" "$rtk_sum"
tar -xzf rtk.tgz -C /out/bin rtk
get /out/bin/hadolint "https://github.com/hadolint/hadolint/releases/download/v2.16.1/hadolint-linux-$hadolint" "$hadolint_sum"
chmod 0755 /out/bin/hadolint
get node.txz "https://nodejs.org/dist/v26.14.0/node-v26.14.0-linux-$node.tar.xz" "$node_sum"
tar -xJf node.txz --strip-components=1 -C /out/node
get /out/bin/kube-linter "https://github.com/stackrox/kube-linter/releases/download/v0.8.3/kube-linter-$kubelinter" "$kubelinter_sum"
chmod 0755 /out/bin/kube-linter
get kubeconform.tgz "https://github.com/yannh/kubeconform/releases/download/v0.8.0/kubeconform-linux-$kubeconform.tar.gz" "$kubeconform_sum"
tar -xzf kubeconform.tgz -C /out/bin kubeconform
