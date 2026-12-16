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

echo "== Network policy and flows over IPv6"
metric() { docker exec "$1" curl -sf "http://localhost:9965/metrics" | awk -v m="$2" '$1 == m { print $2 }'; }
# isolated NODE DIRECTION COUNT: the agent on NODE isolates COUNT pods for DIRECTION.
isolated() { [ "$(metric "$1" "plexus_policy_isolated_pods{direction=\"$2\"}")" = "$3" ]; }
none_isolated() {
    for n in "$cp" "$w"; do
        if ! isolated "$n" ingress 0 || ! isolated "$n" egress 0; then return 1; fi
    done
}
drops_in() { metric "$1" 'plexus_policy_drops_total{direction="ingress"}'; }
# policy NAME YAML-SPEC: applies a network policy in the test namespace.
policy() {
    k apply -f - >/dev/null <<YAML
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata: {name: $1, namespace: $ns}
spec:
$2
YAML
}
unpolicy() {
    k -n "$ns" delete networkpolicy "$@" --wait=true >/dev/null
    retry 30 none_isolated || fail "Policies can be removed" "pods are still isolated"
}
# refused6 POD NODE ADDRESS: no answer from ADDRESS:8080 over IPv6.
refused6() { [ "$(fetch6 "$1" "$2" "$3" /hostname)" = "(no answer)" ]; }
fetch4() { in_pod "$1" "$2" curl -s -m 5 "http://$3:8080$4" || echo "(no answer)"; }
by_name() { k -n "$ns" exec "$1" -- wget -qO- -T 5 "http://$2.$ns.svc.cluster.local:8080/hostname" 2>/dev/null || echo "(no answer)"; }
agents_gone() { [ -z "$(k -n kube-system get pods -l app.kubernetes.io/name=plexus-agent -o name)" ]; }
# flows6 PORT: the IPv6 flows plexus observe shows with PORT at either end, one per line:
# NODE DIRECTION SOURCE DESTINATION VERDICT FLAGS SOURCE-IP DESTINATION-IP, each end as
# NAMESPACE/POD:PORT, or ADDRESS:PORT without a pod.
flows6() {
    plexus -o json observe --port "$1" --last 1000 2>/dev/null | python3 -c '
import json, sys
def end(e):
    pod = e.get("pod")
    return (pod["namespace"] + "/" + pod["name"] if pod else e["ip"]) + ":" + str(e["port"])
for f in json.load(sys.stdin):
    s, d = f["source"], f["destination"]
    if ":" in s["ip"]:
        print(f["node"], f["direction"], end(s), end(d), f["verdict"], f.get("tcp_flags") or "-", s["ip"], d["ip"])
'
}
pod client-b "$cp" '"pause"'
k -n "$ns" label pod client-a role=client >/dev/null
k -n "$ns" apply -f - >/dev/null <<'YAML'
apiVersion: v1
kind: Service
metadata: {name: server-a6}
spec:
  ipFamilyPolicy: SingleStack
  ipFamilies: [IPv6]
  selector: {app: server-a}
  ports: [{port: 8080}]
YAML
k -n "$ns" wait --for=condition=Ready pod/client-b --timeout=120s >/dev/null
sa4=$(pod_ip4 server-a) sb4=$(pod_ip4 server-b)
cp_pid=$(docker inspect -f '{{.State.Pid}}' "$cp")
ca_if=$(plexus endpoints "$ns" | awk '$2 == "client-a" { print $NF }')

[ "$(fetch6 client-a "$cp" "$sb6" /hostname)" = server-b ] || fail "IPv6 connections are observed on both nodes" "client-a -> server-b [$sb6] got no answer"
both_seen() {
    rows=$(flows6 8080)
    echo "$rows" | grep -q "^$cp egress $ns/client-a:[0-9]* $ns/server-b:8080 forwarded SYN $ca6 $sb6\$" &&
        echo "$rows" | grep -q "^$w ingress $ns/client-a:[0-9]* $ns/server-b:8080 forwarded SYN $ca6 $sb6\$"
}
retry 20 both_seen || fail "IPv6 connections are observed on both nodes" "no SYN from client-a to server-b [$sb6] on both nodes: $rows"
seen_rows=$(echo "$rows" | grep " $ns/server-b:8080 forwarded SYN " | tail -2 | awk '{ print $1, $2, $3, "->", $4, $7, "->", $8 }' | paste -sd ';' -)

[ "$(fetch4 client-a "$cp" "$sa4" /hostname)" = server-a ] || fail "A default-deny policy refuses IPv6 connections" "client-a -> server-a over IPv4 fails without a policy"
policy deny-server-a '  podSelector: {matchLabels: {app: server-a}}
  policyTypes: [Ingress]'
retry 30 refused6 client-a "$cp" "$sa6" || fail "A default-deny policy refuses IPv6 connections" "client-a still reaches server-a [$sa6]"
over4=$(fetch4 client-a "$cp" "$sa4" /hostname)
from_node=$(docker exec "$cp" curl -sg -m 3 "http://[$sa6]:8080/hostname" || echo "(no answer)")
unselected=$(fetch6 client-a "$cp" "$sb6" /hostname)
if [ "$over4" != "(no answer)" ] || [ "$from_node" != server-a ] || [ "$unselected" != server-b ]; then
    fail "A default-deny policy refuses IPv6 connections" "under deny-all on server-a: client-a over IPv4 got '$over4'; $cp itself over IPv6 got '$from_node'; client-a -> server-b [$sb6] got '$unselected'"
fi
pass "A default-deny policy refuses IPv6 connections" "deny-all ingress on server-a: client-a's requests to [$sa6]:8080 and $sa4:8080 got no answer; $cp itself got '$from_node' from [$sa6]; client-a -> server-b [$sb6], which no policy selects, answered $unselected"
dropped_seen() {
    drop_row=$(flows6 8080 | grep "^$cp ingress $ns/client-a:[0-9]* $ns/server-a:8080 dropped SYN $ca6 $sa6\$" | tail -1)
    [ -n "$drop_row" ]
}
retry 20 dropped_seen || fail "IPv6 connections are observed on both nodes" "no dropped SYN to server-a [$sa6] on $cp"
pass "IPv6 connections are observed on both nodes" "plexus observe -o json: $seen_rows; the refused one: $(echo "$drop_row" | awk '{ print $1, $2, $3, "->", $4, $5, $6, $7, "->", $8 }')"

# The agent stays away while the policy holds: the IPv6 maps are pinned like the IPv4 ones.
k -n kube-system patch ds plexus-agent --type merge \
    -p '{"spec":{"template":{"spec":{"nodeSelector":{"plexus.dev/e2e":"no-agent"}}}}}' >/dev/null
retry 90 agents_gone || fail "IPv6 policy holds while the agent is away" "agents still running"
away_refused=$(fetch6 client-a "$cp" "$sa6" /hostname)
away_free=$(fetch6 client-a "$cp" "$sb6" /hostname)
k -n kube-system patch ds plexus-agent --type json -p '[{"op":"remove","path":"/spec/template/spec/nodeSelector"}]' >/dev/null
k -n kube-system rollout status ds/plexus-agent --timeout=180s >/dev/null
k wait --for=condition=Ready nodes --all --timeout=180s >/dev/null
if [ "$away_refused" != "(no answer)" ] || [ "$away_free" != server-b ]; then
    fail "IPv6 policy holds while the agent is away" "no agent: client-a -> server-a [$sa6] got '$away_refused', -> server-b [$sb6] got '$away_free'"
fi
pass "IPv6 policy holds while the agent is away" "no agent on either node: client-a -> server-a [$sa6] still refused by the pinned programs, client-a -> server-b [$sb6] answered $away_free"
unpolicy deny-server-a

policy server-b-clients '  podSelector: {matchLabels: {app: server-b}}
  policyTypes: [Ingress]
  ingress: [{from: [{podSelector: {matchLabels: {role: client}}}]}]'
retry 30 isolated "$w" ingress 1 || fail "IPv6 ingress is allowed by pod labels" "server-b is not isolated on $w"
labelled_ok() { [ "$(fetch6 client-a "$cp" "$sb6" /hostname)" = server-b ]; }
retry 30 labelled_ok || fail "IPv6 ingress is allowed by pod labels" "client-a (role=client) cannot reach server-b [$sb6]"
refused6 client-b "$cp" "$sb6" || fail "IPv6 ingress is allowed by pod labels" "client-b (no role) reached server-b [$sb6]"
pass "IPv6 ingress is allowed by pod labels" "server-b ($w) allows ingress from role=client: client-a ($cp, $ca6) answered over IPv6, client-b ($cp, $(pod_ip6 client-b), no role) got no answer"
unpolicy server-b-clients

policy client-egress "  podSelector: {matchLabels: {app: client-a}}
  policyTypes: [Egress]
  egress: [{to: [{ipBlock: {cidr: '$cluster6', except: ['$sa6/128']}}]}]"
retry 30 isolated "$cp" egress 1 || fail "IPv6 address blocks with exceptions are honoured" "client-a is not isolated for egress on $cp"
retry 30 refused6 client-a "$cp" "$sa6" || fail "IPv6 address blocks with exceptions are honoured" "client-a reached server-a [$sa6], the exception"
in_block=$(fetch6 client-a "$cp" "$sb6" /hostname)
over4=$(fetch4 client-a "$cp" "$sb4" /hostname)
if [ "$in_block" != server-b ] || [ "$over4" != "(no answer)" ]; then
    fail "IPv6 address blocks with exceptions are honoured" "egress to $cluster6 except $sa6/128: server-b [$sb6] got '$in_block', server-b over IPv4 ($sb4) got '$over4'"
fi
pass "IPv6 address blocks with exceptions are honoured" "egress to $cluster6 except $sa6/128: server-b [$sb6] answered $in_block; server-a [$sa6] and server-b over IPv4 ($sb4) got no answer"

policy client-egress '  podSelector: {matchLabels: {app: client-a}}
  policyTypes: [Egress]
  egress:
    - to: [{namespaceSelector: {matchLabels: {kubernetes.io/metadata.name: kube-system}}, podSelector: {matchLabels: {k8s-app: kube-dns}}}]
      ports: [{protocol: UDP, port: 53}, {protocol: TCP, port: 53}]
    - to: [{podSelector: {matchLabels: {app: server-b}}}]
      ports: [{port: 8080}]'
svc_b6=$(k -n "$ns" get service server-b6 -o jsonpath='{.spec.clusterIP}')
svc_a6=$(k -n "$ns" get service server-a6 -o jsonpath='{.spec.clusterIP}')
service_ok() { [ "$(by_name client-a server-b6)" = server-b ]; }
retry 30 service_ok || fail "Egress through an IPv6 Service follows its backends" "client-a cannot reach server-b6 ($svc_b6) by name"
to_a6=$(by_name client-a server-a6)
[ "$to_a6" = "(no answer)" ] || fail "Egress through an IPv6 Service follows its backends" "client-a reached server-a6 ($svc_a6): $to_a6"
pass "Egress through an IPv6 Service follows its backends" "egress to DNS and server-b's pods on 8080: server-b6.$ns ([$svc_b6], kube-proxy) answered server-b by name; server-a6.$ns ([$svc_a6]) got no answer"
unpolicy client-egress

udp6() { in_pod client-a "$cp" python3 "$dir/tests/e2e/frames.py" - udp 9 "$sb6"; }
[ "$(udp6)" = refused ] || fail "Replies and ICMPv6 errors about allowed connections pass" "no ICMPv6 port-unreachable from server-b [$sb6] without a policy"
policy client-closed '  podSelector: {matchLabels: {app: client-a}}
  policyTypes: [Ingress]'
retry 30 isolated "$cp" ingress 1 || fail "Replies and ICMPv6 errors about allowed connections pass" "client-a is not isolated on $cp"
reply=$(fetch6 client-a "$cp" "$sb6" /hostname)
error6=$(udp6)
if [ "$reply" != server-b ] || [ "$error6" != refused ]; then
    fail "Replies and ICMPv6 errors about allowed connections pass" "client-a allows no ingress: its request to server-b [$sb6] got '$reply', UDP to port 9: $error6"
fi
pass "Replies and ICMPv6 errors about allowed connections pass" "client-a allows no ingress: its request to server-b [$sb6]:8080 got '$reply'; its UDP datagram to [$sb6]:9 came back refused by server-b's ICMPv6 port-unreachable"
unpolicy client-closed

# Crafted IPv6 frames (frames.py) written onto the host side of client-a's veth in the
# control plane's network namespace; their source, 2001:db8::1, and port identify them.
dropped_there() { sudo nsenter --target "$cp_pid" --net python3 "$dir/tests/e2e/frames.py" "$ca_if" "$@" | awk '{ print $(NF - 2) }'; }
crafted6() { flows6 "$1" | awk -v s="2001:db8::1:$1" '$3 == s'; }
cut_before=$(drops_in "$cp")
refused_frames=$(dropped_there cut6 40303)$(dropped_there deep6 40304)$(dropped_there laterfrag6 40305)
dropped_there syn6 40306 >/dev/null
marker6() { [ -n "$(crafted6 40306)" ]; }
retry 20 marker6 || fail "A cut-short IPv6 transport header is dropped" "the well-formed IPv6 SYN from [2001:db8::1]:40306 was not observed"
sleep 2 # the counters are read every second
cut_after=$(drops_in "$cp")
cut_flows=$(crafted6 40303)$(crafted6 40304)$(crafted6 40305)
if [ "$refused_frames" != 110 ] || [ "$cut_after" != $((${cut_before:-0} + 2)) ] || [ -n "$cut_flows" ]; then
    fail "A cut-short IPv6 transport header is dropped" "dropped at the hook (cut, deep, later fragment): $refused_frames; ingress drops on $cp $cut_before -> $cut_after; flows: $cut_flows"
fi
pass "A cut-short IPv6 transport header is dropped" "on $ca_if ($cp), no policy: the IPv6 UDP packet whose payload length ends 2 bytes into its header ([2001:db8::1]:40303) and the SYN behind seven destination options headers (:40304) failed to send (ENOBUFS), raised ingress drops $cut_before -> $cut_after and showed no flow; the later IPv6 fragment (:40305) was sent and not counted; the well-formed SYN (:40306) showed as $(crafted6 40306 | awk '{ print $2, $6 }')"

policy client-8080 '  podSelector: {matchLabels: {app: client-a}}
  policyTypes: [Ingress]
  ingress: [{ports: [{port: 8080}]}]'
retry 30 isolated "$cp" ingress 1 || fail "Extension headers do not hide the ports" "client-a is not isolated on $cp"
ext_before=$(drops_in "$cp")
hidden=$(dropped_there ext6 40307 9)
allowed=$(dropped_there ext6 40308 8080)
sleep 2
ext_after=$(drops_in "$cp")
if [ "$hidden" != 1 ] || [ "$allowed" != 0 ] || [ "$ext_after" != $((${ext_before:-0} + 1)) ]; then
    fail "Extension headers do not hide the ports" "SYNs behind hop-by-hop and destination options headers: to 9 dropped $hidden, to 8080 dropped $allowed; ingress drops $ext_before -> $ext_after"
fi
pass "Extension headers do not hide the ports" "client-a allows ingress on TCP 8080 only: of two IPv6 SYNs behind a hop-by-hop and a destination options header, the one to port 9 was dropped at its interface ($ext_before -> $ext_after ingress drops), the one to port 8080 passed"
unpolicy client-8080

in_pod client-a "$cp" python3 "$dir/tests/e2e/frames.py" eth0 spoof 40110 "$sb6" "$sa6" >/dev/null
spoof_seen() {
    spoof_row=$(flows6 40110 | grep "^$cp egress $ns/server-b:40110 $ns/server-a:8080 dropped SYN $sb6 $sa6\$" | tail -1)
    [ -n "$spoof_row" ]
}
retry 20 spoof_seen || fail "A pod cannot send with another pod's IPv6 address" "no dropped SYN from server-b's IPv6 address on $cp: $(flows6 40110)"
pass "A pod cannot send with another pod's IPv6 address" "a SYN with source [$sb6]:40110 sent from client-a's eth0: $(echo "$spoof_row" | awk '{ print $1, $2, $3, "->", $4, $5 }')"

# ICMPv6 control messages and ICMP errors, crafted on the host side of client-a's veth as
# above or from its eth0.
drops_out() { metric "$1" 'plexus_policy_drops_total{direction="egress"}'; }
# icmp_flows: the ICMP and ICMPv6 flows plexus observe shows, one per line:
# NODE DIRECTION SOURCE-IP DESTINATION-IP VERDICT TYPE
icmp_flows() {
    plexus -o json observe --last 1000 2>/dev/null | python3 -c '
import json, sys
for f in json.load(sys.stdin):
    if f.get("icmp"):
        print(f["node"], f["direction"], f["source"]["ip"], f["destination"]["ip"], f["verdict"], f["icmp"][0])
'
}
# The counters are read every second: the spoofed SYN's drop above may not be counted yet.
sleep 2
router_before=$(drops_out "$cp")
in_pod client-a "$cp" python3 "$dir/tests/e2e/frames.py" eth0 router6 255 "$ca6" >/dev/null
routers_seen() {
    router_rows=$(icmp_flows | grep -E "^$cp egress $ca6 (ff02::1 dropped 134|fe80::1 dropped 137)\$" | sort -u)
    [ "$(echo "$router_rows" | grep -c .)" = 2 ]
}
retry 20 routers_seen || fail "A pod cannot send router advertisements or redirects" "no dropped router advertisement and redirect from [$ca6] on $cp: $(icmp_flows | grep " $ca6 ")"
sleep 2 # the counters are read every second
router_after=$(drops_out "$cp")
[ "$router_after" = $((${router_before:-0} + 2)) ] || fail "A pod cannot send router advertisements or redirects" "egress drops on $cp $router_before -> $router_after"
pass "A pod cannot send router advertisements or redirects" "no policy isolates client-a: its router advertisement to ff02::1 and redirect to fe80::1, from its own [$ca6] with hop limit 255, raised egress drops on $cp $router_before -> $router_after; plexus observe: $(echo "$router_rows" | awk '{ print $3, "->", $4, $5, "type", $6 }' | paste -sd ';' -)"

ca4=$(pod_ip4 client-a)
policy client-icmp '  podSelector: {matchLabels: {app: client-a}}
  policyTypes: [Ingress, Egress]
  egress: [{to: [{podSelector: {matchLabels: {app: server-b}}}]}]'
if ! retry 30 isolated "$cp" ingress 1 || ! retry 30 isolated "$cp" egress 1; then
    fail "Neighbour discovery passes only with its hop limit" "client-a is not isolated both ways on $cp"
fi
nd_before=$(drops_in "$cp")
nd_frames=$(dropped_there ns6 255)$(dropped_there mld6 1)$(dropped_there ns6 64)$(dropped_there mld6 64)
sleep 2
nd_after=$(drops_in "$cp")
if [ "$nd_frames" != 0011 ] || [ "$nd_after" != $((${nd_before:-0} + 2)) ]; then
    fail "Neighbour discovery passes only with its hop limit" "dropped at the hook (solicitation 255, report 1, solicitation 64, report 64): $nd_frames; ingress drops on $cp $nd_before -> $nd_after"
fi
pass "Neighbour discovery passes only with its hop limit" "client-a allows no ingress: on $ca_if ($cp) a neighbour solicitation with hop limit 255 and a multicast listener report with hop limit 1 passed; the same with hop limit 64 failed to send (ENOBUFS), ingress drops $nd_before -> $nd_after"

# client-a sends UDP datagrams to server-b, which its egress allows, then errors quoting
# server-b's answer to them: to server-a, which it may not reach, and to server-b.
in_pod client-a "$cp" python3 "$dir/tests/e2e/frames.py" - datagram 40320 "$sb4" >/dev/null
in_pod client-a "$cp" python3 "$dir/tests/e2e/frames.py" - datagram 40321 "$sb6" >/dev/null
quote_from_a() { in_pod client-a "$cp" python3 "$dir/tests/e2e/frames.py" eth0 quote "$@" >/dev/null; }
quote_from_a 40320 "$ca4" "$sa4" "$sb4" "$ca4"
quote_from_a 40320 "$ca4" "$sb4" "$sb4" "$ca4"
quote_from_a 40321 "$ca6" "$sa6" "$sb6" "$ca6"
quote_from_a 40321 "$ca6" "$sb6" "$sb6" "$ca6"
errors_seen() {
    error_rows=$(icmp_flows | grep -E "^$cp egress ($ca4 $sa4 dropped 3|$ca4 $sb4 forwarded 3|$ca6 $sa6 dropped 1|$ca6 $sb6 forwarded 1)\$" | sort -u)
    [ "$(echo "$error_rows" | grep -c .)" = 4 ]
}
retry 20 errors_seen || fail "Errors reach only the source of the packet they quote" "port-unreachable errors from client-a quoting server-b's answer: $(icmp_flows | grep "^$cp egress \($ca4\|$ca6\) ")"
pass "Errors reach only the source of the packet they quote" "client-a allows egress to server-b only, after UDP datagrams to $sb4:40320 and [$sb6]:40321: its port-unreachable errors quoting server-b's answer, plexus observe on $cp: $(echo "$error_rows" | awk '{ print $3, "->", $4, $5 }' | paste -sd ';' -)"

# The same quotes reaching client-a's interface: its own datagram, with the other IP version
# in the quoted header, and server-b's answer.
quoted=$(dropped_there quote 40320 192.0.2.1 "$ca4" "$ca4" "$sb4")$(dropped_there quote 40320 192.0.2.1 "$ca4" "$ca4" "$sb4" 6)$(dropped_there quote 40320 192.0.2.1 "$ca4" "$sb4" "$ca4")
quoted6=$(dropped_there quote 40321 2001:db8::1 "$ca6" "$ca6" "$sb6")$(dropped_there quote 40321 2001:db8::1 "$ca6" "$ca6" "$sb6" 4)$(dropped_there quote 40321 2001:db8::1 "$ca6" "$sb6" "$ca6")
if [ "$quoted" != 011 ] || [ "$quoted6" != 011 ]; then
    fail "Errors quoting another IP version are judged as new packets" "dropped at the hook (own datagram, other version, server-b's answer): ICMP $quoted, ICMPv6 $quoted6"
fi
pass "Errors quoting another IP version are judged as new packets" "client-a allows no ingress: on $ca_if ($cp) ICMP and ICMPv6 port-unreachable errors quoting its datagrams to server-b passed; quoting them with IPv6 in the IPv4 header or IPv4 in the IPv6 header, or quoting server-b's answer, they failed to send (ENOBUFS)"
unpolicy client-icmp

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

# An interface MTU of 1300 leaves the Geneve device 1264 bytes, too few for IPv6: the agent
# notices at its next resync, restarts and refuses to set the overlay up.
w_mtu=$(docker exec "$w" cat /sys/class/net/eth0/mtu)
w_agent() { k -n kube-system get pods -l app.kubernetes.io/name=plexus-agent --field-selector "spec.nodeName=$w" -o name | head -1; }
agent_said() { a=$(w_agent) && { k -n kube-system logs "$a" --previous 2>/dev/null; k -n kube-system logs "$a" 2>/dev/null; } | grep -o "$1" | head -1; }
node_ready() { k get node "$w" -o jsonpath='{.status.conditions[?(@.type=="Ready")].status}'; }
docker exec "$w" ip link set eth0 mtu 1300
refused_mtu() { [ -n "$(agent_said 'plexus-geneve would get MTU 1264[^"]*1316')" ] && [ "$(node_ready)" != True ]; }
retry 150 refused_mtu || fail "An overlay MTU below 1280 stops a dual-stack agent" "with $w's eth0 at MTU 1300: agent said '$(agent_said 'MTU [0-9]*')', node Ready $(node_ready)"
said=$(agent_said 'plexus-geneve would get MTU 1264[^"]*1316')
not_ready=$(node_ready)
docker exec "$w" ip link set eth0 mtu "$w_mtu"
k -n kube-system delete "$(w_agent)" --wait=false >/dev/null
k -n kube-system rollout status ds/plexus-agent --timeout=180s >/dev/null
k wait --for=condition=Ready "node/$w" --timeout=180s >/dev/null
retry 60 over6 || fail "An overlay MTU below 1280 stops a dual-stack agent" "client-a -> server-b [$sb6] got no answer once $w's MTU was $w_mtu again"
pass "An overlay MTU below 1280 stops a dual-stack agent" "routing.mode=geneve, $w's eth0 set to MTU 1300: its agent stopped with '$said' and $w went Ready=$not_ready; back to $w_mtu: the agent ran, $w Ready, client-a -> server-b [$sb6] answered over the overlay"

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
