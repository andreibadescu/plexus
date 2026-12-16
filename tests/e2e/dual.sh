#!/bin/sh
# shellcheck disable=SC2310,SC2312 # Every check compares output: a failed command yields empty output, which fails the check.
# Dual-stack checks, run inside the test VM by scripts/e2e on the plexus-dual cluster: dual.sh IMAGE
# Each check prints "PASS | scenario | observation"; the first failure stops the run.
set -eu
image=$1
dir=$(cd "$(dirname "$0")/../.." && pwd) # holds the rendered manifests and the plexus CLI
ns=plexus-e2e
agnhost=registry.k8s.io/e2e-test-images/agnhost:2.61@sha256:101f3357d1ad890c3090e78ea6c6a47dc5137cbe19836796e13d5dcb2b84d2e6
cp=plexus-dual-control-plane
w=plexus-dual-worker
cluster6=fd00:10:244::/56
passed=0
underlay_filtered=false

k() { kubectl --context kind-plexus-dual "$@"; }
plexus() { "$dir/plexus" --context kind-plexus-dual "$@"; }
pass() { passed=$((passed + 1)); echo "PASS | $1 | $2"; }
fail() { echo "FAIL | $1 | $2" >&2; exit 1; }

cleanup() {
    docker rm -f plexus-e2e-echo6 >/dev/null 2>&1 || true
    [ "$underlay_filtered" = false ] || sudo nft delete table bridge plexus-e2e6 2>/dev/null || true
    rm -f "$dir/capture6.txt"
}
trap cleanup EXIT

# retry SECONDS COMMAND...: run COMMAND until it succeeds or SECONDS pass.
retry() {
    end=$(($(date +%s) + $1))
    shift
    until "$@"; do
        [ "$(date +%s)" -lt "$end" ] || return 1
        sleep 2
    done
}

# py EXPRESSION ARGS...: a Python expression over sys.argv, for address arithmetic.
py() { expr=$1 && shift && python3 -c "import ipaddress, sys; print($expr)" "$@"; }
in_cidr() { [ "$(py 'ipaddress.ip_network(sys.argv[1]).subnet_of(ipaddress.ip_network(sys.argv[2]))' "$1" "$2")" = True ]; }
first_host() { py 'ipaddress.ip_network(sys.argv[1])[1]' "$1"; }
pod_ip4() { k -n "$ns" get pod "$1" -o jsonpath='{.status.podIPs[*].ip}' | tr ' ' '\n' | grep -v : || true; }
pod_ip6() { k -n "$ns" get pod "$1" -o jsonpath='{.status.podIPs[*].ip}' | tr ' ' '\n' | grep : || true; }
node_cidr4() { k get node "$1" -o jsonpath='{.spec.podCIDRs[*]}' | tr ' ' '\n' | grep -v : || true; }
node_cidr6() { k get node "$1" -o jsonpath='{.spec.podCIDRs[*]}' | tr ' ' '\n' | grep : || true; }
node_ip4() { k get node "$1" -o jsonpath='{.status.addresses[?(@.type=="InternalIP")].address}' | tr ' ' '\n' | grep -v : || true; }
node_ip6() { k get node "$1" -o jsonpath='{.status.addresses[?(@.type=="InternalIP")].address}' | tr ' ' '\n' | grep : || true; }
plx_links() { docker exec "$1" ip -o link show | grep -c ': plx' || true; }
leased() { docker exec "$1" cat /var/lib/plexus/ipam.json | grep -q "\"$2\": \"$3\""; }
# pod_netns POD NODE: the pod's network namespace, as a path the test VM can enter.
pod_netns() {
    sandbox=$(docker exec "$2" crictl pods --name "^$1\$" --namespace "$ns" --state ready -q | head -1)
    path=$(docker exec "$2" crictl inspectp "$sandbox" |
        python3 -c 'import json, sys; print(next(n["path"] for n in json.load(sys.stdin)["info"]["runtimeSpec"]["linux"]["namespaces"] if n["type"] == "network"))')
    echo "/proc/$(docker inspect -f '{{.State.Pid}}' "$2")/root${path#/var}"
}
in_pod() {
    netns=$(pod_netns "$1" "$2")
    shift 2
    sudo nsenter --net="$netns" "$@"
}
# fetch6 POD NODE ADDRESS PATH: an HTTP request over IPv6 from POD to ADDRESS:8080.
fetch6() { in_pod "$1" "$2" curl -sg -m 5 "http://[$3]:8080$4" || echo "(no answer)"; }
# The address part of agnhost's /clientip answer, "[ADDRESS]:PORT".
client_address() { a=${1%:*} && a=${a#[} && echo "${a%]}"; }

# pod NAME NODE ARGS: an agnhost pod pinned to NODE; the control plane takes pods too.
pod() {
    k apply -f - >/dev/null <<YAML
apiVersion: v1
kind: Pod
metadata:
  name: $1
  namespace: $ns
  labels: {app: $1}
spec:
  nodeSelector: {kubernetes.io/hostname: $2}
  tolerations: [{key: node-role.kubernetes.io/control-plane, operator: Exists, effect: NoSchedule}]
  terminationGracePeriodSeconds: 1
  containers:
    - name: main
      image: $agnhost
      args: [$3]
YAML
}

echo "== Installing $image, dual stack"
k apply -f "$dir/plexus-dual.yaml" >/dev/null
k -n kube-system rollout status ds/plexus-agent --timeout=180s >/dev/null
k wait --for=condition=Ready nodes --all --timeout=180s >/dev/null
k -n kube-system wait --for=condition=Ready pod -l k8s-app=kube-dns --timeout=180s >/dev/null
k delete namespace "$ns" --ignore-not-found --wait=true >/dev/null
k create namespace "$ns" >/dev/null
pod server-a "$cp" '"netexec", "--http-port=8080"'
pod server-b "$w" '"netexec", "--http-port=8080"'
pod client-a "$cp" '"pause"'
k -n "$ns" apply -f - >/dev/null <<'YAML'
apiVersion: v1
kind: Service
metadata: {name: server-b6}
spec:
  ipFamilyPolicy: SingleStack
  ipFamilies: [IPv6]
  selector: {app: server-b}
  ports: [{port: 8080}]
YAML
k -n "$ns" wait --for=condition=Ready pod --all --timeout=180s >/dev/null

echo "== Checks"
observed=
for p in server-a:$cp server-b:$w client-a:$cp; do
    name=${p%%:*} node=${p#*:}
    ip4=$(pod_ip4 "$name") ip6=$(pod_ip6 "$name") cidr4=$(node_cidr4 "$node") cidr6=$(node_cidr6 "$node")
    if [ -z "$cidr6" ] || ! in_cidr "$cidr6" "$cluster6"; then
        fail "Dual-stack pods get an address of each family" "$node has no IPv6 pod CIDR in $cluster6: '$cidr6'"
    fi
    if [ -z "$ip4" ] || [ -z "$ip6" ] || ! in_cidr "$ip4" "$cidr4" || ! in_cidr "$ip6" "$cidr6"; then
        fail "Dual-stack pods get an address of each family" "$name on $node: podIPs '$ip4' '$ip6', node pod CIDRs $cidr4 $cidr6"
    fi
    observed="$observed $name ($node) $ip4 in $cidr4 and $ip6 in $cidr6;"
done
sb6=$(pod_ip6 server-b)
held=$(in_pod server-b "$w" ip -6 -o addr show dev eth0 scope global | awk '{ print $4 }')
default=$(in_pod server-b "$w" ip -6 route show default | tr -s ' ')
case "$default" in
    "default via fe80::1 dev eth0"*) ;;
    *) fail "Dual-stack pods get an address of each family" "server-b's IPv6 default route: '$default'" ;;
esac
[ "$held" = "$sb6/128" ] || fail "Dual-stack pods get an address of each family" "server-b's eth0 holds '$held', not $sb6/128"
pass "Dual-stack pods get an address of each family" "status.podIPs:$observed server-b's eth0 holds $held with '$default'"

sa6=$(pod_ip6 server-a)
ca6=$(pod_ip6 client-a)
same=$(fetch6 client-a "$cp" "$sa6" /hostname)
across=$(fetch6 client-a "$cp" "$sb6" /hostname)
seen=$(client_address "$(fetch6 client-a "$cp" "$sb6" /clientip)")
if [ "$same" != server-a ] || [ "$across" != server-b ] || [ "$seen" != "$ca6" ]; then
    fail "Pods connect over IPv6" "client-a -> server-a [$sa6]: $same; -> server-b [$sb6]: $across, which saw '$seen' (client-a is $ca6)"
fi
pass "Pods connect over IPv6" "client-a ($cp) -> server-a [$sa6] on the same node answered $same; -> server-b [$sb6] on $w answered $across and saw $seen, client-a's own IPv6 address"

svc6=$(k -n "$ns" get service server-b6 -o jsonpath='{.spec.clusterIP}')
resolved=$(k -n "$ns" exec client-a -- nslookup "server-b6.$ns.svc.cluster.local" 2>/dev/null | awk '/^Address/ { a = $NF } END { print a }')
by_name=$(k -n "$ns" exec client-a -- wget -qO- -T 5 "http://server-b6.$ns.svc.cluster.local:8080/hostname" 2>/dev/null || echo "(no answer)")
if [ "$resolved" != "$svc6" ] || [ "$by_name" != server-b ]; then
    fail "Pods reach an IPv6 Service" "server-b6.$ns resolved to '$resolved' (cluster IP $svc6), answered '$by_name'"
fi
pass "Pods reach an IPv6 Service" "server-b6.$ns.svc.cluster.local resolved to $svc6, its IPv6 cluster IP, and through kube-proxy server-b answered $by_name"

docker rm -f plexus-e2e-echo6 >/dev/null 2>&1 || true
docker run -d --rm --name plexus-e2e-echo6 --network kind "$agnhost" netexec --http-port=8080 >/dev/null
echo6=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.GlobalIPv6Address}}{{end}}' plexus-e2e-echo6)
[ -n "$echo6" ] || fail "IPv6 traffic leaving the cluster is masqueraded" "the server outside the cluster has no IPv6 address on the kind network"
answers6() { [ "$(fetch6 client-a "$cp" "$echo6" /hostname)" != "(no answer)" ]; }
retry 30 answers6 || fail "IPv6 traffic leaving the cluster is masqueraded" "the server outside at [$echo6] never answered"
seen=$(client_address "$(fetch6 client-a "$cp" "$echo6" /clientip)")
[ "$seen" = "$(node_ip6 "$cp")" ] || fail "IPv6 traffic leaving the cluster is masqueraded" "the server outside saw '$seen', not $cp's $(node_ip6 "$cp")"
pass "IPv6 traffic leaving the cluster is masqueraded" "client-a ($cp) -> [$echo6]:8080 outside the cluster: the server saw $seen, $cp's IPv6 address"
docker rm -f plexus-e2e-echo6 >/dev/null

cp4=$(node_ip4 "$cp") w4=$(node_ip4 "$w") w6=$(node_ip6 "$w")
cp_cidr6=$(node_cidr6 "$cp") w_cidr6=$(node_cidr6 "$w")
routes6=$(docker exec "$cp" ip -6 route show proto 112 | tr -s ' ')
echo "$routes6" | grep -q "^$w_cidr6 via $w6 dev " || fail "IPv6 routes follow nodes" "natively, $cp has no route to $w_cidr6 via $w6: $routes6"
echo "$routes6" | grep -q "^unreachable $cp_cidr6 " || fail "IPv6 routes follow nodes" "natively, $cp's own $cp_cidr6 is not unreachable: $routes6"
native_routes="natively $w_cidr6 via $w6 and unreachable $cp_cidr6"

before=$(plx_links "$w")
pod tmp "$w" '"pause"'
k -n "$ns" wait --for=condition=Ready pod/tmp --timeout=120s >/dev/null
tmp4=$(pod_ip4 tmp) tmp6=$(pod_ip6 tmp)
if ! leased "$w" ip "$tmp4" || ! leased "$w" ip6 "$tmp6"; then
    fail "Deleting a dual-stack pod frees both addresses" "$tmp4 and $tmp6 are not both leased on $w while tmp runs"
fi
[ "$(plx_links "$w")" -eq $((before + 1)) ] || fail "Deleting a dual-stack pod frees both addresses" "no new interface on $w"
k -n "$ns" delete pod tmp --wait=true >/dev/null
freed() { [ "$(plx_links "$w")" -eq "$before" ] && ! leased "$w" ip "$tmp4" && ! leased "$w" ip6 "$tmp6"; }
retry 60 freed || fail "Deleting a dual-stack pod frees both addresses" "the interface or a lease of $tmp4 / $tmp6 remains on $w"
pass "Deleting a dual-stack pod frees both addresses" "tmp on $w held $tmp4 and $tmp6 in ipam.json; deleted, both leases and its veth went"

k -n kube-system delete pod -l app.kubernetes.io/name=plexus-agent --field-selector "spec.nodeName=$w" --wait=true >/dev/null
k -n kube-system rollout status ds/plexus-agent --timeout=120s >/dev/null
leased "$w" ip6 "$sb6" || fail "Agent restart keeps IPv6 addresses" "$sb6 lost from $w's saved state"
after=$(fetch6 client-a "$cp" "$sb6" /hostname)
if [ "$after" != server-b ] || [ "$(pod_ip6 server-b)" != "$sb6" ]; then
    fail "Agent restart keeps IPv6 addresses" "server-b at [$sb6] answered '$after' after $w's agent restarted"
fi
pass "Agent restart keeps IPv6 addresses" "after $w's agent restarted, ipam.json still holds server-b's $sb6, which it keeps, and client-a reached it over IPv6 ($after)"

status=$(plexus status)
endpoints=$(plexus endpoints "$ns")
routes=$(plexus routes)
for n in "$cp" "$w"; do
    echo "$status" | grep -q "^$n .* $(node_cidr4 "$n"),$(node_cidr6 "$n") " || fail "The CLI shows both families" "plexus status lacks $n's two pod CIDRs: $status"
done
echo "$endpoints" | head -1 | grep -q "IP  *IPV6" || fail "The CLI shows both families" "plexus endpoints has no IPV6 column: $endpoints"
echo "$endpoints" | grep -q "server-b  *$(pod_ip4 server-b)  *$sb6  *$w " || fail "The CLI shows both families" "plexus endpoints lacks server-b's $sb6: $endpoints"
echo "$routes" | grep -q "^$cp  *$w_cidr6  *$w6  *native" || fail "The CLI shows both families" "plexus routes lacks $cp -> $w_cidr6 via $w6: $routes"
pass "The CLI shows both families" "plexus status: $(echo "$status" | awk -v n="$cp" '$1 == n { print $1, $4 }'), $(echo "$status" | awk -v n="$w" '$1 == n { print $1, $4 }'); plexus endpoints: server-b $(pod_ip4 server-b) $sb6 in an IPV6 column; plexus routes: $cp -> $w_cidr6 via $w6"

echo "== Geneve overlay, dual stack"
# The test VM's bridge between the nodes drops frames with IPv6 pod addresses, as a network
# that does not carry them would. The main cluster on the same bridge has no IPv6 pods.
sudo nft -f - <<NFT
table bridge plexus-e2e6
delete table bridge plexus-e2e6
table bridge plexus-e2e6 {
    chain forward {
        type filter hook forward priority 0; policy accept;
        ip6 saddr $cluster6 counter drop
        ip6 daddr $cluster6 counter drop
    }
}
NFT
underlay_filtered=true
drops() { sudo nft list table bridge plexus-e2e6 | awk '{ for (i = 1; i < NF; i++) if ($i == "packets") s += $(i + 1) } END { print s + 0 }'; }
[ "$(fetch6 client-a "$cp" "$sb6" /hostname)" = "(no answer)" ] || fail "Pods connect over IPv6 through the overlay" "client-a reached server-b over IPv6 natively while the bridge drops IPv6 pod addresses"
native_drops=$(drops)
k -n kube-system set env ds/plexus-agent -c agent PLEXUS_ROUTING=geneve >/dev/null
k -n kube-system rollout status ds/plexus-agent --timeout=180s >/dev/null
k wait --for=condition=Ready nodes --all --timeout=120s >/dev/null
over6() { [ "$(fetch6 client-a "$cp" "$sb6" /hostname)" = server-b ]; }
retry 60 over6 || fail "Pods connect over IPv6 through the overlay" "client-a -> server-b [$sb6] got no answer with routing.mode=geneve"
seen=$(client_address "$(fetch6 client-a "$cp" "$sb6" /clientip)")
[ "$seen" = "$ca6" ] || fail "Pods connect over IPv6 through the overlay" "server-b saw '$seen', not client-a's $ca6"
pass "Pods connect over IPv6 through the overlay" "the bridge drops IPv6 pod addresses between the nodes ($native_drops packets dropped): client-a ($cp) -> server-b [$sb6] got no answer natively; with routing.mode=geneve server-b answered and saw $seen, client-a's own address"
route=$(docker exec "$cp" ip -6 route show "$w_cidr6" proto 112 | tr -s ' ')
device6=$(docker exec "$cp" ip -6 -o addr show dev plexus-geneve | awk '{ print $4 }')
case "$route" in
    *"encap ip id 1 src $cp4 dst $w4 "*"dev plexus-geneve"*) ;;
    *) fail "IPv6 routes follow nodes" "with Geneve, $cp's route to $w_cidr6: '$route'" ;;
esac
[ "$device6" = "$(first_host "$cp_cidr6")/128" ] || fail "IPv6 routes follow nodes" "plexus-geneve on $cp holds '$device6'"
geneve_routes="with Geneve '$(echo "$route" | cut -c1-120)', plexus-geneve holding $device6"

echo "== WireGuard, dual stack"
k apply -f "$dir/plexus-dual-wireguard.yaml" >/dev/null
k -n kube-system rollout status ds/plexus-agent --timeout=180s >/dev/null
k wait --for=condition=Ready nodes --all --timeout=120s >/dev/null
retry 60 over6 || fail "IPv6 between pods is encrypted" "client-a -> server-b [$sb6] got no answer with routing.mode=wireguard"
w_ifindex=$(docker exec "$w" cat /sys/class/net/eth0/iflink)
w_veth=$(ip -o link | awk -F': ' -v i="$w_ifindex" '$1 == i { sub(/@.*/, "", $2); print $2 }')
marker=plexus-e2e-secret6-$(date +%s)
sudo python3 "$dir/tests/e2e/frames.py" "$w_veth" capture 6 "$marker" 51871 fd00:10:244: | tee "$dir/capture6.txt" >/dev/null &
capturing=$!
sleep 1
echoed=$(fetch6 client-a "$cp" "$sb6" "/echo?msg=$marker")
wait "$capturing"
captured=$(cat "$dir/capture6.txt")
read -r _ frames _ with_marker _ on_port _ with_pod < "$dir/capture6.txt"
if [ "$echoed" != "$marker" ] || [ "$with_marker" != 0 ] || [ "$on_port" -lt 2 ] || [ "$with_pod" != 0 ]; then
    fail "IPv6 between pods is encrypted" "echo over IPv6: '$echoed'; capture on $w_veth: $captured"
fi
pass "IPv6 between pods is encrypted" "with the bridge dropping IPv6 pod addresses, client-a ($cp) sent '$marker' to server-b [$sb6]'s /echo over IPv6 and got it back; 6 s of $w_veth, $w's link to the bridge: $frames frames, $on_port UDP from or to port 51871, $with_marker holding the marker, $with_pod with an fd00:10:244: address"
route=$(docker exec "$cp" ip -6 route show "$w_cidr6" proto 112 | tr -s ' ')
device6=$(docker exec "$cp" ip -6 -o addr show dev plexus-wg | awk '{ print $4 }')
case "$route" in
    "$w_cidr6 dev plexus-wg "*) ;;
    *) fail "IPv6 routes follow nodes" "with WireGuard, $cp's route to $w_cidr6: '$route'" ;;
esac
[ "$device6" = "$(first_host "$cp_cidr6")/128" ] || fail "IPv6 routes follow nodes" "plexus-wg on $cp holds '$device6'"
pass "IPv6 routes follow nodes" "$cp: $native_routes; $geneve_routes; with WireGuard '$route', plexus-wg holding $device6, and IPv6 between the pods passed WireGuard's per-peer source check"

k delete namespace "$ns" --wait=false >/dev/null
echo "All $passed dual-stack checks passed."
