#!/bin/sh
# shellcheck disable=SC2310,SC2312 # Every check compares output: a failed command yields empty output, which fails the check.
# Pod networking checks, run inside the test VM by scripts/e2e: run.sh IMAGE
# Each check prints "PASS | scenario | observation"; the first failure stops the run.
set -eu
image=$1
dir=$(cd "$(dirname "$0")/../.." && pwd) # holds plexus.yaml (the rendered chart) and the plexus CLI
cli=$dir/plexus
ns=plexus-e2e
agnhost=registry.k8s.io/e2e-test-images/agnhost:2.61@sha256:101f3357d1ad890c3090e78ea6c6a47dc5137cbe19836796e13d5dcb2b84d2e6
cp=plexus-control-plane
w1=plexus-worker
w2=plexus-worker2
passed=0
agent_patched=false
caps_patched=false
follower=
paused_agent=
policy_off=false
services_off=false
other=plexus-e2e-other
# An external IP of the solo Service; the test VM routes it to a node while it is checked.
ext_ip=198.51.100.80
ext_route=false
links_locked=false
links_mode=
links=
dummy_added=false
underlay_filtered=false
geneve_on=false
wireguard_on=false
mtu_changed=false
paused_w2=
router_on=false
bgp_on=false
bgp_labels=false
node_writes=false

k() { kubectl --context kind-plexus "$@"; }
pass() { passed=$((passed + 1)); echo "PASS | $1 | $2"; }
fail() { echo "FAIL | $1 | $2" >&2; exit 1; }

cleanup() {
    if [ "$node_writes" = true ]; then
        k label node "$w1" plexus.dev/e2e- >/dev/null 2>&1 || true
        k annotate node "$w1" plexus.dev/e2e- >/dev/null 2>&1 || true
        rm -f "$dir/ca.crt" "$dir/answer.json"
    fi
    docker rm -f plexus-e2e-echo >/dev/null 2>&1 || true
    [ "$router_on" = false ] || docker rm -f plexus-e2e-router >/dev/null 2>&1 || true
    if [ "$bgp_on" = true ]; then
        k -n kube-system set env ds/plexus-agent -c agent PLEXUS_BGP_ASN- PLEXUS_BGP_PEERS- PLEXUS_BGP_SERVICE_IPS- >/dev/null 2>&1 || true
    fi
    if [ "$bgp_labels" = true ]; then
        k label node --all plexus.dev/e2e-bgp- >/dev/null 2>&1 || true
    fi
    docker exec "$w1" ip netns del plexus-e2e-ghost >/dev/null 2>&1 || true
    docker exec "$w1" ip netns del plexus-e2e-unnamed >/dev/null 2>&1 || true
    if [ "$policy_off" = true ]; then
        k -n kube-system set env ds/plexus-agent -c agent PLEXUS_POLICY=true >/dev/null 2>&1 || true
    fi
    if [ "$services_off" = true ]; then
        k -n kube-system set env ds/plexus-agent -c agent PLEXUS_SERVICES=true >/dev/null 2>&1 || true
    fi
    [ "$ext_route" = false ] || sudo ip route del "$ext_ip/32" 2>/dev/null || true
    [ "$links_locked" = false ] || docker exec "$w1" chmod "$links_mode" "$links" 2>/dev/null || true
    [ "$dummy_added" = false ] || docker exec "$w1" ip link del e2e0 2>/dev/null || true
    [ "$underlay_filtered" = false ] || sudo nft delete table bridge plexus-e2e 2>/dev/null || true
    if [ "$geneve_on" = true ]; then
        k -n kube-system set env ds/plexus-agent -c agent PLEXUS_ROUTING=native PLEXUS_MTU=1400 >/dev/null 2>&1 || true
    fi
    [ -z "$paused_w2" ] || docker exec "$w2" kill -CONT "$paused_w2" 2>/dev/null || true
    [ "$mtu_changed" = false ] || docker exec "$w1" ip link set eth0 mtu 1500 2>/dev/null || true
    if [ "$wireguard_on" = true ]; then
        k apply -f "$dir/plexus.yaml" >/dev/null 2>&1 || true
    fi
    [ -z "$follower" ] || kill "$follower" 2>/dev/null || true
    [ -z "$paused_agent" ] || docker exec "$w1" kill -CONT "$paused_agent" 2>/dev/null || true
    if [ "$caps_patched" = true ]; then
        k -n kube-system patch ds plexus-agent --type json -p "$restore_caps" >/dev/null 2>&1 || true
    fi
    if [ "$agent_patched" = true ]; then
        k -n kube-system patch ds plexus-agent --type json \
            -p '[{"op":"remove","path":"/spec/template/spec/nodeSelector"}]' >/dev/null 2>&1 || true
    fi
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

ip_int() { echo "$1" | awk -F. '{ print (($1 * 256 + $2) * 256 + $3) * 256 + $4 }'; }
in_cidr() {
    awk -v ip="$(ip_int "$1")" -v net="$(ip_int "${2%/*}")" -v bits="${2#*/}" \
        'BEGIN { size = 2 ^ (32 - bits); exit !(int(ip / size) == int(net / size)) }'
}
pod_ip() { k -n "$ns" get pod "$1" -o jsonpath='{.status.podIP}'; }
node_cidr() { k get node "$1" -o jsonpath='{.spec.podCIDR}'; }
node_ip() { k get node "$1" -o jsonpath='{.status.addresses[?(@.type=="InternalIP")].address}'; }
fetch() { k -n "$ns" exec "$1" -- wget -qO- -T 5 "$2" || echo "(no answer)"; }
# outside URL: a request from the test VM, which is outside the cluster on the nodes' network.
outside() { curl -s -m 3 "$1" || echo "(no answer)"; }
svc_ip() { k -n "$ns" get service "$1" -o jsonpath='{.spec.clusterIP}'; }
ms() { date +%s%3N; }
plx_links() { docker exec "$1" ip -o link show | grep -c ': plx' || true; }
leased() { docker exec "$1" cat /var/lib/plexus/ipam.json | grep -q "\"ip\": \"$2\""; }
agents_gone() { [ -z "$(k -n kube-system get pods -l app.kubernetes.io/name=plexus-agent -o name)" ]; }
metric() { docker exec "$1" curl -sf "http://localhost:9965/metrics" | awk -v m="$2" '$1 == m { print $2 }'; }
# Every pod interface on the node is observed.
observed_all() { [ "$(metric "$1" plexus_flow_interfaces)" = "$(plx_links "$1")" ] && [ "$(metric "$1" plexus_flow_observer_up)" = 1 ]; }
# plexus observe table rows: TIME NODE DIRECTION SOURCE DESTINATION PROTO EVENT...
observe_to() { "$cli" observe "$ns" --protocol tcp --port "$2" --last 1000 2>/dev/null | awk -v dst="$1" 'NR > 1 && $5 == dst'; }
# caps CAPABILITIES MAX_UNAVAILABLE: the agents' capabilities, and how many may roll at once.
caps() {
    printf '[{"op":"replace","path":"/spec/template/spec/containers/0/securityContext/capabilities/add","value":%s},' "$1"
    printf '{"op":"replace","path":"/spec/updateStrategy/rollingUpdate/maxUnavailable","value":%s}]' "$2"
}
restore_caps=$(caps '["NET_ADMIN","BPF"]' 1)
# refused POD URL: the request gets no answer within 3 seconds.
refused() { [ "$(k -n "$ns" exec "$1" -- wget -qO- -T 3 "$2" 2>/dev/null || echo "(no answer)")" = "(no answer)" ]; }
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
# unpolicy NAME...: deletes policies and waits until w1's agent isolates no pod any more.
unpolicy() {
    k -n "$ns" delete networkpolicy "$@" --wait=true >/dev/null
    retry 20 none_isolated || fail "Policies can be removed" "pods on $w1 are still isolated"
}
none_isolated() { isolated ingress 0 && isolated egress 0; }
# pod_netns POD NODE [NAMESPACE]: the pod's network namespace, as a path the test VM can enter.
pod_netns() {
    sandbox=$(docker exec "$2" crictl pods --name "^$1\$" --namespace "${3:-$ns}" --state ready -q | head -1)
    path=$(docker exec "$2" crictl inspectp "$sandbox" |
        python3 -c 'import json, sys; print(next(n["path"] for n in json.load(sys.stdin)["info"]["runtimeSpec"]["linux"]["namespaces"] if n["type"] == "network"))')
    # /var/run is an absolute link to /run, which would resolve on this side of /proc/PID/root.
    echo "/proc/$(docker inspect -f '{{.State.Pid}}' "$2")/root${path#/var}"
}
# in_pod POD NODE COMMAND...: runs COMMAND from the test VM in the pod's network namespace.
in_pod() {
    netns=$(pod_netns "$1" "$2")
    shift 2
    sudo nsenter --net="$netns" "$@"
}
# in_node_pod POD NODE COMMAND...: like in_pod, but also in NODE's cgroup, so the Service
# programs on the node's root cgroup apply to its sockets, as they do to the pod's own.
in_node_pod() {
    netns=$(pod_netns "$1" "$2")
    cgroup=$(sed -n 's/^0:://p' "/proc/$(docker inspect -f '{{.State.Pid}}' "$2")/cgroup")
    shift 2
    # shellcheck disable=SC2016 # The script expands in the root shell.
    sudo sh -c 'echo $$ > "/sys/fs/cgroup$1/cgroup.procs" && netns=$2 && shift 2 && exec nsenter --net="$netns" "$@"' sh "$cgroup" "$netns" "$@"
}
# udp_probe POD NODE HOST PORT: answered, refused or timeout.
udp_probe() { in_pod "$1" "$2" python3 "$dir/tests/e2e/frames.py" - udp "$4" "$3"; }

# pod NAME NODE ARGS: an agnhost pod pinned to NODE.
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
  terminationGracePeriodSeconds: 1
  containers:
    - name: main
      image: $agnhost
      args: [$3]
YAML
}

echo "== Installing $image"
k apply -f "$dir/plexus.yaml" >/dev/null
k -n kube-system rollout status ds/plexus-agent --timeout=180s >/dev/null
# Older plexus tags on the nodes only take space. ctr removes just the tag (crictl rmi would
# remove the image with all its tags, including the current one if the content is the same).
for node in "$cp" "$w1" "$w2"; do
    docker exec "$node" ctr -n k8s.io images ls -q | grep '^plexus.local/plexus:' | grep -vx "$image" |
        xargs -r docker exec "$node" ctr -n k8s.io images rm >/dev/null 2>&1 || true
done
k wait --for=condition=Ready nodes --all --timeout=180s >/dev/null
ready=$(k get nodes --no-headers | awk '$2 == "Ready"' | wc -l)
[ "$ready" -eq 3 ] || fail "Nodes become Ready after install" "$ready of 3 nodes Ready"
pass "Nodes become Ready after install" "3 of 3 nodes Ready"
# Pod readiness, not rollout status: a deployment stuck without a CNI for 10 minutes stays
# marked ProgressDeadlineExceeded even after its pods start.
k -n kube-system wait --for=condition=Ready pod -l k8s-app=kube-dns --timeout=180s >/dev/null

echo "== Workloads"
k delete namespace "$ns" "$other" --ignore-not-found --wait=true >/dev/null
k create namespace "$ns" >/dev/null
# server NAME NODE: agnhost netexec answering HTTP on TCP 8080 ("http"), UDP 8081 ("udp") and
# SCTP 8082 ("sctp").
server() {
    k apply -f - >/dev/null <<YAML
apiVersion: v1
kind: Pod
metadata:
  name: $1
  namespace: $ns
  labels: {app: $1}
spec:
  nodeSelector: {kubernetes.io/hostname: $2}
  terminationGracePeriodSeconds: 1
  containers:
    - name: main
      image: $agnhost
      args: ["netexec", "--http-port=8080", "--udp-port=8081", "--sctp-port=8082"]
      ports: [{name: http, containerPort: 8080}, {name: udp, containerPort: 8081, protocol: UDP},
              {name: sctp, containerPort: 8082, protocol: SCTP}]
---
apiVersion: v1
kind: Service
metadata: {name: $1, namespace: $ns}
spec:
  selector: {app: $1}
  ports: [{port: 8080}]
YAML
}
server server-a "$w1"
server server-b "$w2"
pod client-a "$w1" '"pause"'
pod client-b "$w2" '"pause"'
k -n "$ns" wait --for=condition=Ready pod --all --timeout=180s >/dev/null

echo "== Checks"
for n in "$cp" "$w1" "$w2"; do
    retry 60 observed_all "$n" || fail "Pods connect while observed" "$n observes $(metric "$n" plexus_flow_interfaces) of $(plx_links "$n") pod interfaces"
done
for p in server-a:$w1 server-b:$w2 client-a:$w1; do
    name=${p%%:*} node=${p#*:} ip=$(pod_ip "${p%%:*}") cidr=$(node_cidr "${p#*:}")
    in_cidr "$ip" "$cidr" || fail "Pod gets an address from its node's CIDR" "$name $ip not in $node $cidr"
done
pass "Pod gets an address from its node's CIDR" "server-a, client-a in $(node_cidr "$w1"), server-b in $(node_cidr "$w2")"

got=$(fetch client-a "http://$(pod_ip server-a):8080/hostname")
[ "$got" = server-a ] || fail "Same-node pods connect" "got '$got'"
pass "Same-node pods connect" "client-a -> server-a on $w1 answered $got"

got=$(fetch client-a "http://$(pod_ip server-b):8080/hostname")
[ "$got" = server-b ] || fail "Pods on different nodes connect" "got '$got'"
pass "Pods on different nodes connect" "client-a on $w1 -> server-b on $w2 answered $got"

got=$(fetch client-a "http://$(pod_ip server-b):8080/clientip")
[ "${got%:*}" = "$(pod_ip client-a)" ] || fail "The peer sees the real pod address" "server-b saw $got"
pass "The peer sees the real pod address" "server-b saw ${got%:*}, client-a's address"

got=$(fetch client-a "http://server-b.$ns.svc.cluster.local:8080/hostname")
[ "$got" = server-b ] || fail "Pods reach a service by name" "got '$got'"
pass "Pods reach a service by name" "server-b.$ns.svc.cluster.local answered $got"

docker rm -f plexus-e2e-echo >/dev/null 2>&1 || true
docker run -d --rm --name plexus-e2e-echo --network kind "$agnhost" netexec --http-port=8080 >/dev/null
echo_ip=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' plexus-e2e-echo)
answers() { [ "$(fetch "$1" "$2")" != "(no answer)" ]; }
retry 30 answers client-a "http://$echo_ip:8080/hostname" || fail "Traffic leaving the cluster is masqueraded" "outside server never answered"
got=$(fetch client-a "http://$echo_ip:8080/clientip")
[ "${got%:*}" = "$(node_ip "$w1")" ] || fail "Traffic leaving the cluster is masqueraded" "outside server saw $got"
pass "Traffic leaving the cluster is masqueraded" "server outside the cluster saw ${got%:*}, $w1's address"

routes=$(docker exec "$w1" ip -4 route show proto 112)
for n in "$cp" "$w2"; do
    echo "$routes" | grep -q "^$(node_cidr "$n") via $(node_ip "$n") " ||
        fail "Routes follow nodes" "no route to $n in: $routes"
done
echo "$routes" | grep -q "^unreachable $(node_cidr "$w1")" || fail "Routes follow nodes" "no unreachable route in: $routes"
pass "Routes follow nodes" "$w1 routes $(node_cidr "$cp") and $(node_cidr "$w2") via their nodes; own CIDR unreachable"

mtu=$(k -n "$ns" exec client-a -- cat /sys/class/net/eth0/mtu)
[ "$mtu" = 1400 ] || fail "Settings reach the datapath" "pod MTU $mtu, expected 1400"
log=$(k -n kube-system logs ds/plexus-agent --tail=1)
case "$log" in "{"*) ;; *) fail "Settings reach the datapath" "agent log is not JSON: $log" ;; esac
pass "Settings reach the datapath" "mtu=1400 gave pods MTU $mtu; logging.format=json gave JSON logs"

metrics=$(docker exec "$w1" curl -sf "http://localhost:9965/metrics")
for want in "plexus_node_routes 2" 'plexus_agent_requests_total{op="allocate",result="ok"}' \
    "plexus_ipam_capacity_addresses 253" "plexus_build_info"; do
    echo "$metrics" | grep -qF "$want" || fail "Metrics are exposed" "no '$want' in $w1's /metrics"
done
allocated=$(echo "$metrics" | awk '$1 == "plexus_ipam_allocated_addresses" { print $2 }')
[ "${allocated:-0}" -ge 2 ] || fail "Metrics are exposed" "allocated addresses $allocated on $w1"
pass "Metrics are exposed" "$w1 /metrics: 2 node routes, $allocated of 253 addresses allocated, request counters"

status=$("$cli" status) || fail "The CLI reports every node" "plexus status exited non-zero: $status"
for n in "$cp" "$w1" "$w2"; do
    row=$(echo "$status" | awk -v n="$n" '$1 == n')
    echo "$row" | awk -v cidr="$(node_cidr "$n")" '$2 == "ready" && $4 == cidr && $5 ~ /\/253$/ && $6 == 2 { ok = 1 } END { exit !ok }' ||
        fail "The CLI reports every node" "unexpected row for $n: $row"
done
"$cli" status -o json | grep -q '"agent": "ready"' || fail "The CLI reports every node" "no JSON output"
pass "The CLI reports every node" "plexus status: 3 nodes ready, pod CIDRs match, 2 routes each, exit 0"

row=$("$cli" endpoints "$ns" | awk '$2 == "server-a"')
ep_ip=$(echo "$row" | awk '{ print $3 }')
ep_node=$(echo "$row" | awk '{ print $4 }')
ep_if=$(echo "$row" | awk '{ print $5 }')
if [ "$ep_ip" != "$(pod_ip server-a)" ] || [ "$ep_node" != "$w1" ]; then
    fail "The CLI lists endpoints" "server-a row: $row"
fi
docker exec "$w1" ip link show "$ep_if" >/dev/null || fail "The CLI lists endpoints" "interface $ep_if not on $w1"
pass "The CLI lists endpoints" "server-a at $ep_ip on $ep_node through $ep_if, which exists on the node"

routes_rows=$("$cli" routes | awk 'NR > 1' | wc -l)
via=$("$cli" routes | awk -v n="$w1" -v d="$(node_cidr "$w2")" '$1 == n && $2 == d { print $3 }')
if [ "$routes_rows" -ne 6 ] || [ "$via" != "$(node_ip "$w2")" ]; then
    fail "The CLI lists routes" "$routes_rows routes; $w1 reaches $(node_cidr "$w2") via '$via'"
fi
pass "The CLI lists routes" "6 routes; $w1 reaches $(node_cidr "$w2") via $via"

echo "== Services"
# No kube-proxy runs: the agents reach the API server by the control plane's name, and
# plexus balances every Service, the cluster DNS and the kubernetes Service included.
kube_proxy=$(k -n kube-system get daemonset kube-proxy --ignore-not-found -o name)
kube_rules=$(docker exec "$w1" sh -c 'iptables-save 2>/dev/null; nft list ruleset 2>/dev/null' | grep -c 'KUBE-SVC' || true)
api_host=$(k -n kube-system get daemonset plexus-agent -o jsonpath='{.spec.template.spec.containers[0].env[?(@.name=="KUBERNETES_SERVICE_HOST")].value}')
dns_ip=$(k -n kube-system get service kube-dns -o jsonpath='{.spec.clusterIP}')
if [ -n "$kube_proxy" ] || [ "$kube_rules" != 0 ] || [ "$api_host" != "$cp" ]; then
    fail "Pods reach Services without kube-proxy" "kube-proxy: ${kube_proxy:-none}; KUBE-SVC rules on $w1: $kube_rules; agents' API server: ${api_host:-the Service}"
fi
got=$(fetch client-a "http://server-b.$ns:8080/hostname")
[ "$got" = server-b ] || fail "Pods reach Services without kube-proxy" "client-a -> server-b.$ns got '$got'"
pass "Pods reach Services without kube-proxy" "no kube-proxy DaemonSet and no KUBE-SVC rules on $w1, agents reach the API server at $api_host; 3 nodes Ready; client-a resolved server-b.$ns through the DNS cluster IP $dns_ip and server-b answered"

# web: two backends on different nodes, with a NodePort and a UDP port. solo, solo-local
# and solo-internal: server-b alone, behind a NodePort and an external IP, with
# externalTrafficPolicy: Local, and with internalTrafficPolicy: Local. empty: no backends.
for p in web-1:$w1 web-2:$w2; do
    k apply -f - >/dev/null <<YAML
apiVersion: v1
kind: Pod
metadata: {name: ${p%%:*}, namespace: $ns, labels: {app: web}}
spec:
  nodeSelector: {kubernetes.io/hostname: ${p#*:}}
  terminationGracePeriodSeconds: 1
  containers: [{name: main, image: $agnhost, args: ["netexec", "--http-port=8080", "--udp-port=8081"]}]
YAML
done
k apply -f - >/dev/null <<YAML
apiVersion: v1
kind: Service
metadata: {name: web, namespace: $ns}
spec:
  type: NodePort
  selector: {app: web}
  ports:
    - {name: http, port: 80, targetPort: 8080, nodePort: 30080}
    - {name: udp, port: 81, targetPort: 8081, protocol: UDP}
---
apiVersion: v1
kind: Service
metadata: {name: solo, namespace: $ns}
spec:
  type: NodePort
  selector: {app: server-b}
  externalIPs: [$ext_ip]
  ports: [{port: 8080, nodePort: 30082}]
---
apiVersion: v1
kind: Service
metadata: {name: solo-local, namespace: $ns}
spec:
  type: NodePort
  externalTrafficPolicy: Local
  selector: {app: server-b}
  ports: [{port: 8080, nodePort: 30083}]
---
apiVersion: v1
kind: Service
metadata: {name: solo-internal, namespace: $ns}
spec:
  internalTrafficPolicy: Local
  selector: {app: server-b}
  ports: [{port: 8080}]
---
apiVersion: v1
kind: Service
metadata: {name: empty, namespace: $ns}
spec:
  selector: {app: nobody}
  ports: [{port: 80}]
YAML
k -n "$ns" wait --for=condition=Ready pod/web-1 pod/web-2 --timeout=120s >/dev/null
web_ip=$(svc_ip web)
sb_svc=$(svc_ip server-b)
w1_ip=$(node_ip "$w1")
w2_ip=$(node_ip "$w2")
vm_ip=$(ip -4 route get "$w2_ip" | awk '{ for (i = 1; i < NF; i++) if ($i == "src") print $(i + 1) }')
# hosts COUNT: which backends answer COUNT connections from client-a to web, as "NAME N, ...".
hosts() {
    k -n "$ns" exec client-a -- sh -c "for i in \$(seq $1); do wget -qO- -T 3 http://$web_ip/hostname; echo; done" 2>/dev/null |
        sort | uniq -c | awk '{ printf "%s %s, ", $2, $1 }'
}
spread() { answered=$(hosts 20); case "$answered" in *web-1*web-2*) true ;; *) false ;; esac; }
retry 30 spread || fail "Connections are spread over the ready backends" "20 connections from client-a to $web_ip: ${answered:-none}"
pass "Connections are spread over the ready backends" "20 connections from client-a ($w1) to web's cluster IP $web_ip:80 answered by ${answered%, }"

udp_answer() { udp_from=$(in_node_pod client-a "$w1" python3 "$dir/tests/e2e/frames.py" - udpfrom 81 "$web_ip"); [ "$udp_from" = "answered from $web_ip:81" ]; }
retry 10 udp_answer || fail "Replies come from the Service address" "an unconnected UDP socket in client-a's namespace sent to $web_ip:81: $udp_from"
pass "Replies come from the Service address" "an unconnected UDP socket in client-a's namespace and $w1's cgroup sent to $web_ip:81: $udp_from"

got=$(docker exec "$w1" curl -s -m 5 "http://$web_ip/hostname" || true)
case "$got" in web-1 | web-2) ;; *) fail "The node reaches Services" "$w1 got '$got' from $web_ip" ;; esac
pass "The node reaches Services" "curl in $w1's own network namespace to $web_ip:80 answered $got"

got=$(k -n "$ns" exec server-b -- wget -qO- -T 5 "http://server-b.$ns:8080/hostname" 2>/dev/null || echo "(no answer)")
[ "$got" = server-b ] || fail "A pod reaches itself through its Service" "server-b got '$got'"
pass "A pod reaches itself through its Service" "server-b, the only backend of server-b.$ns, got '$got' through it"

empty_ip=$(svc_ip empty)
start=$(ms)
out=$(k -n "$ns" exec client-a -- wget -qO- -T 5 "http://$empty_ip/" 2>&1 || true)
took=$(($(ms) - start))
if ! echo "$out" | grep -q 'Connection refused' || [ "$took" -ge 3000 ]; then
    fail "A Service without backends refuses connections" "client-a -> $empty_ip:80 after $took ms: $out"
fi
pass "A Service without backends refuses connections" "client-a -> empty ($empty_ip:80): '$(echo "$out" | grep -m1 'Connection refused')' after $took ms, kubectl exec included"

int_ip=$(svc_ip solo-internal)
local_only() {
    near=$(fetch client-b "http://$int_ip:8080/hostname")
    far=$(k -n "$ns" exec client-a -- wget -qO- -T 5 "http://$int_ip:8080/hostname" 2>&1 || true)
    [ "$near" = server-b ] && echo "$far" | grep -q 'Connection refused'
}
retry 20 local_only || fail "A local internal traffic policy uses only the node's backends" "client-b ($w2): $near; client-a ($w1): $far"
pass "A local internal traffic policy uses only the node's backends" "solo-internal ($int_ip:8080), its only backend on $w2: client-b on $w2 got $near; client-a on $w1: '$(echo "$far" | grep -m1 'Connection refused')'"

nodeports() {
    near=$(outside "http://$w2_ip:30082/clientip")
    far=$(outside "http://$w1_ip:30082/clientip")
    [ "${near%:*}" = "$vm_ip" ] && [ "${far%:*}" = "$w1_ip" ]
}
retry 20 nodeports || fail "NodePorts answer from outside the cluster" "from the test VM ($vm_ip): $w2_ip:30082 -> $near, $w1_ip:30082 -> $far"
pass "NodePorts answer from outside the cluster" "from the test VM ($vm_ip), solo's NodePort 30082: on $w2, server-b's node, server-b saw ${near%:*}; on $w1 it answered too and server-b saw ${far%:*}, $w1's address"

local_policy() {
    kept=$(outside "http://$w2_ip:30083/clientip")
    gone=$(outside "http://$w1_ip:30083/clientip")
    [ "${kept%:*}" = "$vm_ip" ] && [ "$gone" = "(no answer)" ]
}
retry 20 local_policy || fail "A local external traffic policy keeps the client's address" "$w2_ip:30083 -> $kept, $w1_ip:30083 -> $gone"
pass "A local external traffic policy keeps the client's address" "solo-local's NodePort 30083 from the test VM: on $w2 server-b saw ${kept%:*}, the VM's own address; on $w1, without a backend: $gone"

ext_route=true
sudo ip route replace "$ext_ip/32" via "$w1_ip"
external() { [ "$(outside "http://$ext_ip:8080/hostname")" = server-b ]; }
retry 20 external || fail "External IPs are served" "$ext_ip:8080 via $w1: $(outside "http://$ext_ip:8080/hostname")"
sudo ip route del "$ext_ip/32"
ext_route=false
pass "External IPs are served" "the test VM routed solo's external IP $ext_ip via $w1: $ext_ip:8080 answered server-b, which runs on $w2"

frontends=$(metric "$w1" plexus_service_frontends)
backends=$(metric "$w1" plexus_service_backends)
syncs=$(metric "$w1" 'plexus_service_syncs_total{result="ok"}')
interfaces=$(metric "$w1" plexus_service_interfaces)
failed=$(metric "$w1" plexus_service_interfaces_failed)
refused_count=$(metric "$w1" plexus_service_frontends_refused)
if [ "${frontends:-0}" -le 0 ] || [ "${backends:-0}" -le 0 ] || [ "${syncs:-0}" -le 0 ] ||
    [ "${interfaces:-0}" -le 0 ] || [ "$failed" != 0 ] || [ "$refused_count" != 0 ]; then
    fail "Service metrics are exposed" "frontends $frontends, backends $backends, ok syncs $syncs, interfaces $interfaces, failed $failed, refused $refused_count on $w1"
fi
pass "Service metrics are exposed" "$w1 /metrics: $frontends frontends, $backends backend entries, $syncs ok syncs, $interfaces interfaces with the programs, $failed failed, $refused_count refused frontends"

# high: server-b behind w1's own address as an external IP, on a port masqueraded replies use.
k apply -f - >/dev/null <<YAML
apiVersion: v1
kind: Service
metadata: {name: high, namespace: $ns}
spec:
  selector: {app: server-b}
  externalIPs: [$w1_ip]
  ports: [{port: 40000, targetPort: 8080}]
YAML
high_refused() {
    from_vm=$(outside "http://$w1_ip:40000/hostname")
    from_pod=$(fetch client-a "http://$w1_ip:40000/hostname")
    refused_count=$(metric "$w1" plexus_service_frontends_refused)
    [ "$from_vm" = "(no answer)" ] && [ "$from_pod" = server-b ] && [ "$refused_count" = 1 ]
}
retry 20 high_refused || fail "A node address in the masquerade range is not served from outside" "high ($w1_ip:40000): test VM -> $from_vm, client-a -> $from_pod, refused on $w1: $refused_count"
k -n "$ns" delete service high --wait=true >/dev/null
pass "A node address in the masquerade range is not served from outside" "high lists $w1's address $w1_ip as an external IP on port 40000: the test VM got $from_vm, client-a on $w1 got $from_pod, $w1 counts $refused_count refused frontend"

# reuse: one backend at a time behind NodePort 30084; the test VM keeps its source port.
reuse_pod() {
    k apply -f - >/dev/null <<YAML
apiVersion: v1
kind: Pod
metadata: {name: $1, namespace: $ns, labels: {app: reuse}}
spec:
  nodeSelector: {kubernetes.io/hostname: $2}
  terminationGracePeriodSeconds: 1
  containers: [{name: main, image: $agnhost, args: ["netexec", "--http-port=8080"]}]
YAML
    k -n "$ns" wait --for=condition=Ready "pod/$1" --timeout=120s >/dev/null
}
reuse_pod reuse-a "$w2"
k apply -f - >/dev/null <<YAML
apiVersion: v1
kind: Service
metadata: {name: reuse, namespace: $ns}
spec:
  type: NodePort
  selector: {app: reuse}
  ports: [{port: 8080, nodePort: 30084}]
YAML
http_from() { python3 "$dir/tests/e2e/frames.py" - httpfrom 30084 "$w1_ip" 40123; }
first_reuse() { first=$(http_from); [ "$first" = reuse-a ]; }
retry 20 first_reuse || fail "A reused client port reaches a new backend" "the test VM from port 40123 -> $w1_ip:30084: $first"
k -n "$ns" delete pod reuse-a --wait=true >/dev/null
reuse_pod reuse-b "$w1"
reuse_b_serves() { [ "$(outside "http://$w1_ip:30084/hostname")" = reuse-b ]; }
retry 20 reuse_b_serves || fail "A reused client port reaches a new backend" "reuse-b does not answer on $w1_ip:30084"
again=$(http_from)
[ "$again" = reuse-b ] || fail "A reused client port reaches a new backend" "the test VM from port 40123 again, after reuse-a ($w2) was replaced by reuse-b ($w1): $again"
k -n "$ns" delete service reuse --wait=true >/dev/null
k -n "$ns" delete pod reuse-b --wait=false >/dev/null
pass "A reused client port reaches a new backend" "the test VM from port 40123 to $w1_ip:30084: $first; after reuse-a ($w2) was deleted and reuse-b ($w1) started, the same port reached $again"

# An interface appears on w1 while the agent cannot pin links: STATUS fails naming it.
links=/sys/fs/bpf/plexus/$w1/services/links
links_mode=$(docker exec "$w1" stat -c %a "$links")
docker exec "$w1" chmod 555 "$links"
links_locked=true
docker exec "$w1" sh -c 'ip link add e2e0 type dummy && ip addr add 203.0.113.99/32 dev e2e0 && ip link set e2e0 up'
dummy_added=true
cni_status() {
    docker exec "$w1" sh -c "echo '{\"cniVersion\":\"1.1.0\",\"name\":\"plexus\",\"type\":\"plexus\"}' |
        CNI_COMMAND=STATUS CNI_PATH=/opt/cni/bin /opt/cni/bin/plexus" 2>&1
}
# nudge: a Service change makes the agents sync at once instead of at the next resync.
nudge() { k -n "$ns" label service web "plexus.dev/e2e-sync=$(date +%s%N)" --overwrite >/dev/null; }
unattached() {
    nudge
    failed=$(metric "$w1" plexus_service_interfaces_failed)
    status=$(cni_status) && return 1
    echo "$status" | grep -q e2e0 && [ "$failed" = 1 ]
}
retry 60 unattached || fail "An interface that refuses the Service programs keeps the node unavailable" "STATUS on $w1: ${status:-exit 0}; failed interfaces: $failed"
unavailable=$status
docker exec "$w1" chmod "$links_mode" "$links"
links_locked=false
attached_again() {
    nudge
    failed=$(metric "$w1" plexus_service_interfaces_failed)
    cni_status >/dev/null && [ "$failed" = 0 ]
}
retry 60 attached_again || fail "An interface that refuses the Service programs keeps the node unavailable" "STATUS on $w1 after links can be pinned again: $(cni_status); failed interfaces: $failed"
docker exec "$w1" ip link del e2e0
dummy_added=false
k wait --for=condition=Ready nodes --all --timeout=120s >/dev/null
pass "An interface that refuses the Service programs keeps the node unavailable" "e2e0 added to $w1 with its link pins read-only: STATUS failed with $(echo "$unavailable" | tr -d '\n' | cut -c1-200), 1 failed interface; pins writable again: STATUS exit 0, 0 failed"

k -n "$ns" delete pod web-2 --wait=true >/dev/null
only_web1() { answered=$(hosts 10); [ "$answered" = "web-1 10, " ]; }
retry 30 only_web1 || fail "Backends follow their pods" "10 connections to $web_ip after deleting web-2: $answered"
pass "Backends follow their pods" "web-2 deleted: 10 of 10 connections from client-a to $web_ip answered by web-1"

echo "== Flows"
sb=$ns/server-b:8080
fetch client-a "http://$(pod_ip server-b):8080/hostname" >/dev/null
# The newest SYN client-a sent to server-b, and the same connection arriving on server-b's node.
syn_seen() {
    rows=$(observe_to "$sb" 8080)
    src=$(echo "$rows" | awk -v n="$w1" -v c="$ns/client-a:" '$2 == n && $3 == "egress" && index($4, c) == 1 && $8 == "SYN" { s = $4 } END { print s }')
    [ -n "$src" ] && echo "$rows" | awk -v n="$w2" -v s="$src" '$2 == n && $3 == "ingress" && $4 == s && $8 == "SYN" { ok = 1 } END { exit !ok }'
}
retry 20 syn_seen || fail "A connection between pods on different nodes is observed on both nodes" "rows to $sb: $(observe_to "$sb" 8080 | tail -5)"
pass "A connection between pods on different nodes is observed on both nodes" "$src -> $sb: SYN egress on $w1 and ingress on $w2"

fin_seen() {
    fin=$(observe_to "$sb" 8080 | awk -v n="$w1" -v s="$src" '$2 == n && $3 == "egress" && $4 == s && $8 ~ /^FIN/ && $9 ~ /^\([0-9]+$/ && $11 > 0 { print $8, $9, $10, $11, $12 }' | tail -1)
    [ -n "$fin" ]
}
retry 20 fin_seen || fail "The end of a connection is reported" "no FIN with counts for $src"
pass "The end of a connection is reported" "$src -> $sb on $w1: $fin"

"$cli" observe "$ns" --protocol tcp --follow > "$dir/follow.out" 2> "$dir/follow.err" &
follower=$!
following() { grep -q 'following flows on 3 nodes' "$dir/follow.err"; }
retry 30 following || fail "Following shows new flows" "never followed: $(cat "$dir/follow.err")"
fetch client-a "http://$(pod_ip server-a):8080/hostname" >/dev/null
followed() { awk -v c="$ns/client-a:" -v d="$ns/server-a:8080" 'index($4, c) == 1 && $5 == d && $8 == "SYN" { ok = 1 } END { exit !ok }' "$dir/follow.out"; }
retry 20 followed || fail "Following shows new flows" "no SYN to server-a in: $(tail -5 "$dir/follow.out")"
kill "$follower" 2>/dev/null || true
follower=
pass "Following shows new flows" "plexus observe --follow printed client-a -> server-a:8080 SYN on $w1 while running"

events=$(metric "$w1" plexus_flow_events_total)
if [ "$(metric "$w1" plexus_flow_observer_up)" != 1 ] || [ "$(metric "$w1" plexus_flow_interfaces)" != "$(plx_links "$w1")" ] ||
    [ "${events:-0}" -le 0 ]; then
    fail "Flow metrics are exposed" "up $(metric "$w1" plexus_flow_observer_up), interfaces $(metric "$w1" plexus_flow_interfaces) of $(plx_links "$w1"), events $events"
fi
pass "Flow metrics are exposed" "$w1 /metrics: observer up, $(plx_links "$w1") of $(plx_links "$w1") pod interfaces observed, $events events"
pass "Pods connect while observed" "every pod interface observed on all 3 nodes while same-node, cross-node, service and egress checks passed"

echo "== Frames the observer skips, lost events"
# Crafted frames (frames.py) written onto the host side of client-a's veth in w1's network
# namespace. They leave through its egress hook and the pod drops them. Their TEST-NET-1
# source, 192.0.2.1, and source port identify them.
client_if=$("$cli" endpoints "$ns" | awk '$2 == "client-a" { print $5 }')
w1_pid=$(docker inspect -f '{{.State.Pid}}' "$w1")
frames() { sudo nsenter --target "$w1_pid" --net python3 "$dir/tests/e2e/frames.py" "$client_if" "$@" >/dev/null; }
# dropped_there KIND PORT: how many of the frames the program on the interface dropped.
dropped_there() { sudo nsenter --target "$w1_pid" --net python3 "$dir/tests/e2e/frames.py" "$client_if" "$@" | awk '{ print $(NF - 2) }'; }
# Direction and event of the flows observed on w1 from 192.0.2.1:PORT.
crafted() { "$cli" observe --port "$1" --last 1000 2>/dev/null | awk -v n="$w1" -v s="192.0.2.1:$1" 'NR > 1 && $2 == n && $4 == s { print $3, $8 }'; }
frames short 40002
frames tagged 40003
frames syn 40001
# The programs run as each frame is sent, so once the last SYN shows, the others were seen.
syn_crafted() { [ "$(crafted 40001)" = "ingress SYN" ]; }
retry 20 syn_crafted || fail "A TCP header shorter than 20 bytes is not reported" "the well-formed SYN from 192.0.2.1:40001 was not observed: $(crafted 40001)"
short=$(crafted 40002)
[ -z "$short" ] || fail "A TCP header shorter than 20 bytes is not reported" "the SYN with data offset 4 was observed: $short"
pass "A TCP header shorter than 20 bytes is not reported" "on $client_if ($w1): no flow for the SYN with data offset 4 from 192.0.2.1:40002; the well-formed SYN from :40001 showed as ingress SYN"
tagged=$(crafted 40003)
[ -z "$tagged" ] || fail "Tagged frames are not reported" "the tagged SYN was observed: $tagged"
pass "Tagged frames are not reported" "on $client_if ($w1): no flow for the SYN behind 802.1Q tag 100 from 192.0.2.1:40003"

# No policy isolates client-a yet, so only a cut-short header can be dropped here.
drops_in() { metric "$w1" 'plexus_policy_drops_total{direction="ingress"}'; }
cut_before=$(drops_in)
refused_frames=$(dropped_there cut 40004)$(dropped_there tinyfrag 40005)$(dropped_there laterfrag 40006)
frames syn 40007
marker_seen() { [ "$(crafted 40007)" = "ingress SYN" ]; }
retry 20 marker_seen || fail "A cut-short transport header is dropped" "the well-formed SYN from 192.0.2.1:40007 was not observed: $(crafted 40007)"
two_dropped() { [ "$(drops_in)" -ge $((${cut_before:-0} + 2)) ]; }
retry 10 two_dropped || fail "A cut-short transport header is dropped" "ingress drops on $w1 $cut_before -> $(drops_in)"
sleep 2 # the counters are read every second: a third drop would show by now
cut_after=$(drops_in)
cut_flows=$(crafted 40004)$(crafted 40005)$(crafted 40006)
# Frames dropped at the hook, in order: cut, first fragment, later fragment.
if [ "$cut_after" != $((${cut_before:-0} + 2)) ] || [ -n "$cut_flows" ] || [ "$refused_frames" != 110 ]; then
    fail "A cut-short transport header is dropped" "ingress drops on $w1 $cut_before -> $cut_after (2 expected); dropped at the hook (cut, first, later fragment): $refused_frames; flows: $cut_flows"
fi
pass "A cut-short transport header is dropped" "on $client_if ($w1), no policy: the UDP packet ending 2 bytes into its header, the rest of a header after it (192.0.2.1:40004), and the TCP first fragment with 8 header bytes (:40005) failed to send (ENOBUFS), raised ingress drops $cut_before -> $cut_after and showed no flow; the later fragment (:40006) was sent and not counted"

# Pause w1's agent so the ring buffer (about 5,400 events) overflows, then time the metric.
lost_before=$(metric "$w1" plexus_flow_events_lost_total)
agent_id=$(docker exec "$w1" crictl ps --name '^agent$' --label io.kubernetes.pod.namespace=kube-system --state running -q | head -1)
agent_pid=$(docker exec "$w1" crictl inspect --output go-template --template '{{.info.pid}}' "$agent_id")
paused_agent=$agent_pid
docker exec "$w1" kill -STOP "$agent_pid"
frames flood 20000 8000
docker exec "$w1" kill -CONT "$agent_pid"
paused_agent=
resumed=$(ms)
lost_rose() { [ "$(metric "$w1" plexus_flow_events_lost_total)" -gt "${lost_before:-0}" ]; }
until lost_rose || [ $(($(ms) - resumed)) -gt 10000 ]; do sleep 0.2; done
took=$(($(ms) - resumed))
lost_after=$(metric "$w1" plexus_flow_events_lost_total)
if [ "${lost_after:-0}" -le "${lost_before:-0}" ] || [ "$took" -gt 2000 ]; then
    fail "Lost events reach the metric within seconds" "plexus_flow_events_lost_total $lost_before -> $lost_after, $took ms after the agent resumed"
fi
pass "Lost events reach the metric within seconds" "8,000 new flows on $client_if while $w1's agent was paused: plexus_flow_events_lost_total $lost_before -> $lost_after, $took ms after it resumed"

echo "== Network policy"
k label namespace "$ns" team=e2e >/dev/null
k -n "$ns" label pod client-a role=client >/dev/null
k create namespace "$other" >/dev/null
k apply -f - >/dev/null <<YAML
apiVersion: v1
kind: Pod
metadata: {name: outsider, namespace: $other, labels: {role: client}}
spec:
  nodeSelector: {kubernetes.io/hostname: $w1}
  terminationGracePeriodSeconds: 1
  containers: [{name: main, image: $agnhost, args: ["pause"]}]
YAML
k -n "$ns" wait --for=condition=Ready pod/client-b --timeout=120s >/dev/null
k -n "$other" wait --for=condition=Ready pod/outsider --timeout=120s >/dev/null
sa=$(pod_ip server-a)
sb_ip=$(pod_ip server-b)
reaches() { [ "$(fetch "$1" "$2")" != "(no answer)" ]; }
# isolated DIRECTION COUNT: the agent on w1 isolates COUNT pods for DIRECTION.
isolated() { [ "$(metric "$w1" "plexus_policy_isolated_pods{direction=\"$1\"}")" = "$2" ]; }
outsider_refused() { [ "$(k -n "$other" exec outsider -- wget -qO- -T 3 "$1" 2>/dev/null || echo "(no answer)")" = "(no answer)" ]; }
# sctp_connects POD HOST: an SCTP association to HOST:8082 is established within 3 seconds.
sctp_connects() { k -n "$ns" exec "$1" -- /agnhost connect "$2:8082" --protocol=sctp --timeout=3s >/dev/null 2>&1; }
[ "$(udp_probe client-a "$w1" "$sa" 8081)" = answered ] || fail "Named ports and protocols are honoured" "server-a's UDP 8081 does not answer without a policy"
sctp_connects client-a "$sa" || fail "SCTP ports are honoured" "no SCTP association to server-a:8082 without a policy (does the kernel have the sctp module?)"

policy deny-server-a '  podSelector: {matchLabels: {app: server-a}}
  policyTypes: [Ingress]'
retry 20 refused client-a "http://$sa:8080/hostname" || fail "A default-deny policy refuses new connections" "client-a still reaches server-a"
pass "A default-deny policy refuses new connections" "deny-all ingress on server-a: client-a's request to $sa:8080 got no answer in 3 s"
got=$(docker exec "$w1" curl -s -m 3 "http://$sa:8080/hostname" || true)
[ "$got" = server-a ] || fail "The pod's node can always reach it" "$w1 got '$got' from server-a"
pass "The pod's node can always reach it" "under deny-all, $w1 itself got '$got' from server-a"
got=$(fetch client-a "http://$sb_ip:8080/hostname")
[ "$got" = server-b ] || fail "Pods no policy selects accept every connection" "client-a -> server-b got '$got'"
pass "Pods no policy selects accept every connection" "under the policy on server-a, client-a -> server-b answered $got"
dropped_seen() {
    row=$("$cli" observe "$ns" --port 8080 --verdict dropped --last 1000 2>/dev/null |
        awk -v n="$w1" -v d="$ns/server-a:8080" -v c="$ns/client-a:" 'NR > 1 && $2 == n && $3 == "ingress" && index($4, c) == 1 && $5 == d && $7 == "dropped" && $8 == "SYN"' | tail -1)
    [ -n "$row" ]
}
retry 20 dropped_seen || fail "Dropped connections show in flows" "no dropped SYN to server-a in plexus observe"
pass "Dropped connections show in flows" "plexus observe --verdict dropped: $(echo "$row" | awk '{ print $2, $3, $4, "->", $5, $7, $8 }')"

policy deny-server-a '  podSelector: {matchLabels: {app: server-a}}
  policyTypes: [Ingress]
  ingress:
    - from: [{namespaceSelector: {matchLabels: {team: e2e}}, podSelector: {matchLabels: {role: client}}}]
      ports: [{port: http}]'
drops_before=$(metric "$w1" 'plexus_policy_drops_total{direction="ingress"}')
retry 20 reaches client-a "http://$sa:8080/hostname" || fail "Ingress is allowed by pod and namespace labels" "client-a cannot reach server-a"
refused client-b "http://$sa:8080/hostname" || fail "Ingress is allowed by pod and namespace labels" "client-b reached server-a"
outsider_refused "http://$sa:8080/hostname" || fail "Ingress is allowed by pod and namespace labels" "the outsider reached server-a"
pass "Ingress is allowed by pod and namespace labels" "from role=client in team=e2e: client-a answered; client-b (no role) and $other/outsider (namespace unlabelled) got no answer"
udp=$(udp_probe client-a "$w1" "$sa" 8081)
[ "$udp" = timeout ] || fail "Named ports and protocols are honoured" "UDP 8081 under a TCP http-only rule: $udp"
pass "Named ports and protocols are honoured" "only TCP port \"http\" allowed: client-a reached TCP 8080; UDP 8081 timed out (it answered before the policy)"
! sctp_connects client-a "$sa" || fail "SCTP ports are honoured" "SCTP 8082 associated under a TCP http-only rule"
isolated=$(metric "$w1" 'plexus_policy_isolated_pods{direction="ingress"}')
rules=$(metric "$w1" plexus_policy_rules)
syncs=$(metric "$w1" 'plexus_policy_syncs_total{result="ok"}')
drops_after=$(metric "$w1" 'plexus_policy_drops_total{direction="ingress"}')
if [ "$isolated" != 1 ] || [ "${rules:-0}" -le 0 ] || [ "${syncs:-0}" -le 0 ] || [ "${drops_after:-0}" -le "${drops_before:-0}" ]; then
    fail "Policy metrics are exposed" "isolated $isolated, rules $rules, syncs $syncs, ingress drops $drops_before -> $drops_after"
fi
pass "Policy metrics are exposed" "$w1 /metrics: $syncs ok syncs, $isolated pod isolated for ingress, $rules rules, ingress drops $drops_before -> $drops_after"

policy deny-server-a '  podSelector: {matchLabels: {app: server-a}}
  policyTypes: [Ingress]
  ingress: [{from: [{podSelector: {matchLabels: {role: client}}}], ports: [{protocol: SCTP, port: 8082}]}]'
retry 20 sctp_connects client-a "$sa" || fail "SCTP ports are honoured" "no SCTP association to server-a:8082 under a rule for it"
refused client-a "http://$sa:8080/hostname" || fail "SCTP ports are honoured" "TCP 8080 answered under an SCTP-only rule"
pass "SCTP ports are honoured" "only TCP port \"http\" allowed: client-a's SCTP association to $sa:8082 failed (it associated before the policy); only SCTP 8082 allowed: it associated, and TCP 8080 got no answer"

policy deny-server-a '  podSelector: {matchLabels: {app: server-a}}
  policyTypes: [Ingress]
  ingress: [{from: [{podSelector: {matchLabels: {role: client}}}], ports: [{port: 8000, endPort: 8100}]}]'
retry 20 reaches client-a "http://$sa:8080/hostname" || fail "Port ranges are honoured" "8000-8100 does not let 8080 through"
policy deny-server-a '  podSelector: {matchLabels: {app: server-a}}
  policyTypes: [Ingress]
  ingress: [{from: [{podSelector: {matchLabels: {role: client}}}], ports: [{port: 8081, endPort: 8100}]}]'
retry 20 refused client-a "http://$sa:8080/hostname" || fail "Port ranges are honoured" "8081-8100 lets 8080 through"
pass "Port ranges are honoured" "TCP 8000-8100: client-a reached 8080; TCP 8081-8100: no answer"
unpolicy deny-server-a

policy client-egress '  podSelector: {matchLabels: {app: client-a}}
  policyTypes: [Egress]
  egress:
    - to: [{namespaceSelector: {matchLabels: {kubernetes.io/metadata.name: kube-system}}, podSelector: {matchLabels: {k8s-app: kube-dns}}}]
      ports: [{protocol: UDP, port: 53}, {protocol: TCP, port: 53}]
    - to: [{podSelector: {matchLabels: {app: server-b}}}]
      ports: [{port: 8080}]'
by_name() { [ "$(fetch client-a "http://server-b.$ns:8080/hostname")" = server-b ]; }
retry 20 isolated egress 1 || fail "Egress through a Service follows its backends" "client-a is not isolated for egress"
retry 20 by_name || fail "Egress through a Service follows its backends" "client-a cannot reach server-b by name"
refused client-a "http://server-a.$ns:8080/hostname" || fail "Egress through a Service follows its backends" "client-a reached server-a's Service"
refused client-a "http://$sa:8080/hostname" || fail "Egress through a Service follows its backends" "client-a reached server-a's address"
pass "Egress through a Service follows its backends" "egress to DNS and server-b's pods: server-b.$ns:8080 answered by name; server-a.$ns:8080 and $sa:8080 got no answer"

policy client-egress "  podSelector: {matchLabels: {app: client-a}}
  policyTypes: [Egress]
  egress: [{to: [{ipBlock: {cidr: 10.244.0.0/16, except: [$sa/32]}}]}]"
retry 20 refused client-a "http://$sa:8080/hostname" || fail "Address blocks with exceptions are honoured" "client-a reached server-a"
got=$(fetch client-a "http://$sb_ip:8080/hostname")
[ "$got" = server-b ] || fail "Address blocks with exceptions are honoured" "client-a -> server-b got '$got'"
pass "Address blocks with exceptions are honoured" "egress to 10.244.0.0/16 except $sa/32: server-b answered, server-a did not"
unpolicy client-egress

policy server-closed '  podSelector: {matchLabels: {app: server-a}}
  policyTypes: [Ingress, Egress]
  ingress: [{from: [{podSelector: {matchLabels: {app: client-a}}}]}]'
retry 20 isolated egress 1 || fail "Replies to allowed connections pass" "server-a is not isolated for egress"
retry 20 reaches client-a "http://$sa:8080/hostname" || fail "Replies to allowed connections pass" "client-a got no answer from server-a"
pass "Replies to allowed connections pass" "server-a allows ingress from client-a and no egress: client-a's request got '$(fetch client-a "http://$sa:8080/hostname")'"
unpolicy server-closed

[ "$(udp_probe client-a "$w1" "$sb_ip" 9)" = refused ] || fail "Errors about allowed connections pass" "no port-unreachable from server-b without a policy"
policy client-closed '  podSelector: {matchLabels: {app: client-a}}
  policyTypes: [Ingress]'
retry 20 isolated ingress 1 || fail "Errors about allowed connections pass" "client-a is not isolated on $w1"
udp=$(udp_probe client-a "$w1" "$sb_ip" 9)
[ "$udp" = refused ] || fail "Errors about allowed connections pass" "UDP to server-b:9 under deny-all ingress: $udp"
pass "Errors about allowed connections pass" "client-a allows no ingress: its UDP datagram to $sb_ip:9 came back refused by server-b's ICMP port-unreachable"
unpolicy client-closed

syncs_before=$(metric "$w1" 'plexus_policy_syncs_total{result="ok"}')
policy isolated-egress '  podSelector: {matchLabels: {isolated: "yes"}}
  policyTypes: [Egress]'
# The policy is handled once the agent has synced after it: Kubernetes promises isolation
# from the first packet only for pods created after that.
synced_since() { [ "$(metric "$w1" 'plexus_policy_syncs_total{result="ok"}')" -gt "${syncs_before:-0}" ]; }
retry 20 synced_since || fail "A new pod is isolated before it starts" "no policy sync on $w1"
sleep 1
for p in starter:yes starter-free:no; do
    k apply -f - >/dev/null <<YAML
apiVersion: v1
kind: Pod
metadata: {name: ${p%%:*}, namespace: $ns, labels: {isolated: "${p#*:}"}}
spec:
  nodeSelector: {kubernetes.io/hostname: $w1}
  restartPolicy: Never
  containers: [{name: main, image: $agnhost, args: ["connect", "$sb_ip:8080", "--timeout=5s"]}]
YAML
done
finished() { case "$(k -n "$ns" get pod "$1" -o jsonpath='{.status.phase}')" in Succeeded | Failed) true ;; *) false ;; esac; }
both_finished() { finished starter && finished starter-free; }
retry 90 both_finished || fail "A new pod is isolated before it starts" "the connecting pods did not finish"
isolated_phase=$(k -n "$ns" get pod starter -o jsonpath='{.status.phase}')
free_phase=$(k -n "$ns" get pod starter-free -o jsonpath='{.status.phase}')
if [ "$isolated_phase" != Failed ] || [ "$free_phase" != Succeeded ]; then
    fail "A new pod is isolated before it starts" "isolated pod $isolated_phase, unlabelled pod $free_phase"
fi
pass "A new pod is isolated before it starts" "agnhost connect $sb_ip:8080 as the first action: the pod under egress deny-all $isolated_phase ($(k -n "$ns" logs starter 2>&1 | tail -1)), the same pod unlabelled $free_phase"
k -n "$ns" delete pod starter starter-free --wait=false >/dev/null
unpolicy isolated-egress

in_pod client-a "$w1" python3 "$dir/tests/e2e/frames.py" eth0 spoof 40100 "$sb_ip" "$sa" >/dev/null
spoof_seen() {
    row=$("$cli" observe --port 40100 --verdict dropped --last 1000 2>/dev/null |
        awk -v n="$w1" 'NR > 1 && $2 == n && $3 == "egress" && $4 ~ /server-b:40100$/ && $7 == "dropped"' | tail -1)
    [ -n "$row" ]
}
retry 20 spoof_seen || fail "A pod cannot send with another pod's address" "no dropped SYN from server-b's address on $w1"
pass "A pod cannot send with another pod's address" "a SYN with source $sb_ip:40100 sent from client-a's eth0: $(echo "$row" | awk '{ print $2, $3, $4, "->", $5, $7 }')"

links_before=$(plx_links "$w1")
ghost=$(docker exec "$w1" sh -c 'ip netns del plexus-e2e-ghost 2>/dev/null; ip netns add plexus-e2e-ghost
echo "{\"cniVersion\":\"1.1.0\",\"name\":\"plexus\",\"type\":\"plexus\"}" |
    CNI_COMMAND=ADD CNI_CONTAINERID=plexus-e2e-ghost CNI_NETNS=/var/run/netns/plexus-e2e-ghost CNI_IFNAME=eth0 \
    CNI_ARGS="K8S_POD_NAMESPACE=plexus-e2e;K8S_POD_NAME=ghost" CNI_PATH=/opt/cni/bin /opt/cni/bin/plexus
echo " exit=$?"
ip netns del plexus-e2e-ghost' 2>/dev/null)
code=$(echo "$ghost" | python3 -c 'import json, sys; print(json.JSONDecoder().raw_decode(sys.stdin.read())[0].get("code"))' 2>/dev/null || echo none)
leftover=$(docker exec "$w1" sh -c 'grep -c plexus-e2e-ghost /var/lib/plexus/ipam.json || true')
if [ "$code" != 11 ] || [ "$leftover" != 0 ] || [ "$(plx_links "$w1")" != "$links_before" ] || echo "$ghost" | grep -q ' exit=0'; then
    fail "ADD fails until the datapath is attached" "ADD for an unknown pod: $ghost; leases left: $leftover; pod interfaces $links_before -> $(plx_links "$w1")"
fi
pass "ADD fails until the datapath is attached" "ADD for plexus-e2e/ghost, unknown to the API: CNI error $code, no lease or interface left on $w1"

unnamed=$(docker exec "$w1" sh -c 'ip netns del plexus-e2e-unnamed 2>/dev/null; ip netns add plexus-e2e-unnamed
echo "{\"cniVersion\":\"1.1.0\",\"name\":\"plexus\",\"type\":\"plexus\"}" |
    CNI_COMMAND=ADD CNI_CONTAINERID=plexus-e2e-unnamed CNI_NETNS=/var/run/netns/plexus-e2e-unnamed CNI_IFNAME=eth0 \
    CNI_PATH=/opt/cni/bin /opt/cni/bin/plexus
echo " exit=$?"
ip netns del plexus-e2e-unnamed' 2>/dev/null)
cni_field() { echo "$unnamed" | python3 -c 'import json, sys; print(json.JSONDecoder().raw_decode(sys.stdin.read())[0].get(sys.argv[1]))' "$1" 2>/dev/null || echo none; }
code=$(cni_field code)
msg=$(cni_field msg)
leftover=$(docker exec "$w1" sh -c 'grep -c plexus-e2e-unnamed /var/lib/plexus/ipam.json || true')
if [ "$code" != 102 ] || [ "$leftover" != 0 ] || [ "$(plx_links "$w1")" != "$links_before" ] ||
    echo "$unnamed" | grep -q ' exit=0' || ! echo "$msg" | grep -q K8S_POD_NAME; then
    fail "ADD without the pod's name is refused" "ADD without CNI_ARGS: $unnamed; leases left: $leftover; pod interfaces $links_before -> $(plx_links "$w1")"
fi
pass "ADD without the pod's name is refused" "ADD without CNI_ARGS, policy on: CNI error $code ($msg), no lease or interface left on $w1"

# Kept for the checks below: server-a refuses new connections while the agents change.
policy deny-server-a '  podSelector: {matchLabels: {app: server-a}}
  policyTypes: [Ingress]'
retry 20 refused client-a "http://$sa:8080/hostname" || fail "Policy holds while the agent is away" "deny-all on server-a not enforced"

docker exec "$w1" ip route add 10.244.250.0/24 via "$(node_ip "$w2")" proto 112
stale_gone() { [ -z "$(docker exec "$w1" ip -4 route show 10.244.250.0/24)" ]; }
retry 60 stale_gone || fail "Stale routes are removed" "10.244.250.0/24 still present after 60s"
pass "Stale routes are removed" "a stray proto 112 route on $w1 was removed by the agent"

before=$(plx_links "$w2")
pod tmp "$w2" '"pause"'
k -n "$ns" wait --for=condition=Ready pod/tmp --timeout=120s >/dev/null
tmp_ip=$(pod_ip tmp)
leased "$w2" "$tmp_ip" || fail "Deleting a pod frees its interface and address" "$tmp_ip not leased while running"
[ "$(plx_links "$w2")" -eq $((before + 1)) ] || fail "Deleting a pod frees its interface and address" "no new interface"
k -n "$ns" delete pod tmp --wait=true >/dev/null
freed() { [ "$(plx_links "$w2")" -eq "$before" ] && ! leased "$w2" "$tmp_ip"; }
retry 60 freed || fail "Deleting a pod frees its interface and address" "interface or lease of $tmp_ip remains"
pass "Deleting a pod frees its interface and address" "$tmp_ip released and its veth removed on $w2"

server_b=$(pod_ip server-b)
k -n kube-system delete pod -l app.kubernetes.io/name=plexus-agent --field-selector "spec.nodeName=$w2" --wait=true >/dev/null
k -n kube-system rollout status ds/plexus-agent --timeout=120s >/dev/null
leased "$w2" "$server_b" || fail "Agent restart keeps pod addresses" "$server_b lost from the saved state"
got=$(fetch client-a "http://$server_b:8080/hostname")
[ "$got" = server-b ] || fail "Agent restart keeps pod addresses" "server-b unreachable after restart"
pod tmp2 "$w2" '"pause"'
k -n "$ns" wait --for=condition=Ready pod/tmp2 --timeout=120s >/dev/null
[ "$(pod_ip tmp2)" != "$server_b" ] || fail "Agent restart keeps pod addresses" "new pod reused $server_b"
pass "Agent restart keeps pod addresses" "after restarting $w2's agent server-b kept $server_b; a new pod got $(pod_ip tmp2)"

# The restarted agent's flows are new, so a SYN on w2 to server-b comes from after the restart.
retry 60 observed_all "$w2" || fail "A restarted agent observes existing pods" "$w2 observes $(metric "$w2" plexus_flow_interfaces) of $(plx_links "$w2") pod interfaces"
fetch client-a "http://$server_b:8080/hostname" >/dev/null
syn_after_restart() { observe_to "$sb" 8080 | awk -v n="$w2" '$2 == n && $3 == "ingress" && $8 == "SYN" { ok = 1 } END { exit !ok }'; }
retry 20 syn_after_restart || fail "A restarted agent observes existing pods" "no SYN to server-b on $w2 after the restart"
pass "A restarted agent observes existing pods" "$w2 observes all $(plx_links "$w2") pod interfaces again; a new connection to server-b was observed there"

# Without BPF and with policy on, the agents refuse to start: all of them at once, since
# none would become ready for the rollout to go on.
caps_patched=true
k -n kube-system patch ds plexus-agent --type json -p "$(caps '["NET_ADMIN"]' '"100%"')" >/dev/null
none_ready() { [ "$(k get nodes --no-headers | awk '$2 == "Ready"' | wc -l)" -eq 0 ]; }
retry 180 none_ready || fail "An agent that cannot enforce policy keeps its node NotReady" "nodes: $(k get nodes --no-headers | awk '{ print $1, $2 }' | tr '\n' ' ')"
ready_agents=$(k -n kube-system get pods -l app.kubernetes.io/name=plexus-agent -o jsonpath='{range .items[*]}{.status.containerStatuses[0].ready}{"\n"}{end}' | grep -c true || true)
[ "$ready_agents" = 0 ] || fail "An agent that cannot enforce policy keeps its node NotReady" "$ready_agents agents ready without BPF"
refused client-a "http://$sa:8080/hostname" || fail "An agent that cannot enforce policy keeps its node NotReady" "client-a reached server-a while the agents were down"
got=$(fetch client-a "http://$server_b:8080/hostname")
[ "$got" = server-b ] || fail "An agent that cannot enforce policy keeps its node NotReady" "client-a -> server-b got '$got'"
why=$(k -n kube-system logs ds/plexus-agent --previous --tail=1 2>/dev/null | grep -o 'network policies cannot be enforced[^"]*' | head -1 | cut -c1-60)
pass "An agent that cannot enforce policy keeps its node NotReady" "without BPF, policy on: 0 of 3 nodes Ready, 0 agents ready (${why:-no log}); client-a -> server-a still refused, -> server-b answered"

# Without BPF the balancer cannot load either, so Services go off too.
policy_off=true
services_off=true
k -n kube-system set env ds/plexus-agent -c agent PLEXUS_POLICY=false PLEXUS_SERVICES=false >/dev/null
k -n kube-system rollout status ds/plexus-agent --timeout=180s >/dev/null
k wait --for=condition=Ready nodes --all --timeout=120s >/dev/null || fail "An observer that cannot load leaves pod networking working" "a node is not Ready"
got=$(fetch client-a "http://$server_b:8080/hostname")
[ "$got" = server-b ] || fail "An observer that cannot load leaves pod networking working" "client-a -> server-b got '$got'"
unavailable() { [ "$(metric "$w1" plexus_flow_observer_up)" = 0 ]; }
retry 30 unavailable || fail "An observer that cannot load leaves pod networking working" "observer still up on $w1"
out=$("$cli" observe 2>&1) && fail "An observer that cannot load leaves pod networking working" "plexus observe exited 0: $out"
count=$(echo "$out" | grep -c 'the flow observer is unavailable' || true)
[ "$count" = 3 ] || fail "An observer that cannot load leaves pod networking working" "$count nodes unavailable: $out"
reason=$(echo "$out" | grep -m1 'unavailable' | sed 's/.*unavailable: //' | cut -c1-80)
pass "An observer that cannot load leaves pod networking working" "without BPF, policy off: nodes Ready, client-a -> server-b answered; plexus observe exit 1, 3 nodes unavailable ($reason)"
got=$(fetch client-a "http://$sa:8080/hostname")
[ "$got" = server-a ] || fail "Turning policy off removes enforcement" "client-a -> server-a got '$got' with policy off"
pass "Turning policy off removes enforcement" "agents started with policy.enabled=false removed the pinned datapath: client-a -> server-a answered $got despite deny-server-a"
balancer_gone() { ! docker exec "$w1" test -e "/sys/fs/bpf/plexus/$w1/services"; }
retry 30 balancer_gone || fail "Turning Service load balancing off removes it" "/sys/fs/bpf/plexus/$w1/services is still there"
refused client-a "http://$sb_svc:8080/hostname" || fail "Turning Service load balancing off removes it" "client-a -> $sb_svc:8080 answered with Services off"

k -n kube-system patch ds plexus-agent --type json -p "$restore_caps" >/dev/null
k -n kube-system set env ds/plexus-agent -c agent PLEXUS_POLICY=true PLEXUS_SERVICES=true >/dev/null
caps_patched=false
policy_off=false
services_off=false
k -n kube-system rollout status ds/plexus-agent --timeout=180s >/dev/null
k wait --for=condition=Ready nodes --all --timeout=120s >/dev/null
retry 30 refused client-a "http://$sa:8080/hostname" || fail "A default-deny policy refuses new connections" "not enforced again after the agents came back"
balanced_again() { [ "$(fetch client-a "http://$sb_svc:8080/hostname")" = server-b ]; }
retry 60 balanced_again || fail "Turning Service load balancing off removes it" "client-a -> $sb_svc:8080 does not answer with Services back on"
pass "Turning Service load balancing off removes it" "agents started with services.enabled=false removed /sys/fs/bpf/plexus/$w1/services: client-a -> server-b's cluster IP $sb_svc:8080 got no answer; with it back on, server-b answered"

for verb in DEL DEL STATUS; do
    docker exec "$w1" sh -c "echo '{\"cniVersion\":\"1.1.0\",\"name\":\"plexus\",\"type\":\"plexus\"}' |
        CNI_COMMAND=$verb CNI_CONTAINERID=plexus-e2e-missing CNI_IFNAME=eth0 CNI_PATH=/opt/cni/bin /opt/cni/bin/plexus" ||
        fail "DEL is idempotent and STATUS reports ready" "$verb failed"
done
pass "DEL is idempotent and STATUS reports ready" "DEL twice for an unknown container and STATUS exit 0 on $w1"

agent_patched=true
k -n kube-system patch ds plexus-agent --type merge \
    -p '{"spec":{"template":{"spec":{"nodeSelector":{"plexus.dev/e2e":"no-agent"}}}}}' >/dev/null
retry 60 agents_gone || fail "Pods wait for the agent" "agents still running"
refused client-a "http://$sa:8080/hostname" || fail "Policy holds while the agent is away" "client-a reached server-a without agents"
got=$(fetch client-a "http://$(pod_ip server-b):8080/hostname")
[ "$got" = server-b ] || fail "Policy holds while the agent is away" "client-a -> server-b got '$got' without agents"
pass "Policy holds while the agent is away" "no agent on any node: client-a -> server-a still refused by the pinned programs, client-a -> server-b answered $got"
by_cluster_ip=$(fetch client-a "http://$sb_svc:8080/hostname")
by_node_port=$(outside "http://$w1_ip:30082/hostname")
if [ "$by_cluster_ip" != server-b ] || [ "$by_node_port" != server-b ]; then
    fail "Services keep working while the agent is away" "client-a -> $sb_svc:8080: $by_cluster_ip; test VM -> $w1_ip:30082: $by_node_port"
fi
pass "Services keep working while the agent is away" "no agent on any node: client-a -> server-b's cluster IP $sb_svc:8080 answered $by_cluster_ip; the test VM -> $w1_ip:30082 answered $by_node_port"
pod waiter "$w1" '"pause"'
sleep 20
phase=$(k -n "$ns" get pod waiter -o jsonpath='{.status.phase}')
[ "$phase" != Running ] || fail "Pods wait for the agent" "waiter is Running without an agent"
events=$(k -n "$ns" get events --field-selector involvedObject.name=waiter -o jsonpath='{.items[*].message}')
missing=$("$cli" status) && fail "The CLI reports missing agents" "plexus status exited 0 without agents"
echo "$missing" | awk 'NR > 1 && $2 != "missing" { bad = 1 } END { exit bad }' ||
    fail "The CLI reports missing agents" "$missing"
pass "The CLI reports missing agents" "plexus status exits 1 and shows every agent as missing"
node_msg=$(k get node "$w1" -o jsonpath='{.status.conditions[?(@.type=="Ready")].message}')
k -n kube-system patch ds plexus-agent --type json -p '[{"op":"remove","path":"/spec/template/spec/nodeSelector"}]' >/dev/null
agent_patched=false
k -n kube-system rollout status ds/plexus-agent --timeout=120s >/dev/null
k -n "$ns" wait --for=condition=Ready pod/waiter --timeout=240s >/dev/null ||
    fail "Pods wait for the agent" "waiter did not start after the agent returned"
pass "Pods wait for the agent" "without an agent: phase $phase; events: ${events:-none}; node: ${node_msg:-none}; then Running"

echo "== Geneve overlay"
# The test VM's bridge between the nodes drops frames with pod addresses, as a network that
# does not carry them would; Geneve between node addresses passes.
underlay_filter() {
    sudo nft -f - <<'NFT'
table bridge plexus-e2e
delete table bridge plexus-e2e
table bridge plexus-e2e {
    chain forward {
        type filter hook forward priority 0; policy accept;
        ip saddr 10.244.0.0/16 counter drop
        ip daddr 10.244.0.0/16 counter drop
    }
}
NFT
}
underlay_drops() { sudo nft list table bridge plexus-e2e | awk '{ for (i = 1; i < NF; i++) if ($i == "packets") s += $(i + 1) } END { print s + 0 }'; }
# first_host CIDR: the overlay device's address, the first host of a node's pod CIDR.
first_host() { net=${1%/*}; echo "${net%.*}.$((${net##*.} + 1))"; }
w1_cidr=$(node_cidr "$w1")
w2_cidr=$(node_cidr "$w2")
w1_overlay=$(first_host "$w1_cidr")
sb_ip=$(pod_ip server-b)
underlay_filtered=true
underlay_filter
refused client-a "http://$sb_ip:8080/hostname" || fail "Pods connect across nodes over the overlay" "client-a reached server-b natively while the test VM drops pod addresses between the nodes"
native_drops=$(underlay_drops)
geneve_on=true
k -n kube-system set env ds/plexus-agent -c agent PLEXUS_ROUTING=geneve PLEXUS_MTU- >/dev/null
k -n kube-system rollout status ds/plexus-agent --timeout=180s >/dev/null
k wait --for=condition=Ready nodes --all --timeout=120s >/dev/null
over() { [ "$(fetch client-a "http://$sb_ip:8080/hostname")" = server-b ]; }
retry 60 over || fail "Pods connect across nodes over the overlay" "client-a -> server-b got no answer with routing.mode=geneve"
got=$(fetch client-a "http://$sb_ip:8080/clientip")
[ "${got%:*}" = "$(pod_ip client-a)" ] || fail "Pods connect across nodes over the overlay" "server-b saw $got"
pass "Pods connect across nodes over the overlay" "the test VM's bridge drops pod addresses between the nodes ($native_drops packets dropped): client-a ($w1) -> server-b ($w2) got no answer with native routing; with routing.mode=geneve server-b answered and saw ${got%:*}, client-a's own address"

routes=$(docker exec "$w1" ip -4 route show proto 112)
for n in "$cp" "$w2"; do
    line=$(echo "$routes" | grep "^$(node_cidr "$n") ")
    case "$line" in
        *"encap ip id 1 "*"dst $(node_ip "$n") "*"dev plexus-geneve "*"src $w1_overlay"*) ;;
        *) fail "Routes go through the overlay" "route to $n on $w1: ${line:-none}; all: $routes" ;;
    esac
done
device=$(docker exec "$w1" ip -4 -o addr show dev plexus-geneve | awk '{ print $4 }')
mode=$("$cli" routes | awk -v n="$w1" -v d="$w2_cidr" '$1 == n && $2 == d { print $3, $4 }')
if [ "$device" != "$w1_overlay/32" ] || [ "$mode" != "$w2_ip geneve" ]; then
    fail "Routes go through the overlay" "plexus-geneve on $w1 holds '$device'; plexus routes: '$mode'"
fi
pass "Routes go through the overlay" "$w1: $(echo "$routes" | grep "^$w2_cidr " | tr -s ' ' | cut -c1-140); plexus-geneve holds $device; plexus routes: $w1 -> $w2_cidr via $mode"

server mtu-server "$w2"
pod mtu-client "$w1" '"pause"'
k -n "$ns" wait --for=condition=Ready pod/mtu-server pod/mtu-client --timeout=120s >/dev/null
node_mtu=$(docker exec "$w1" cat /sys/class/net/eth0/mtu)
client_mtu=$(k -n "$ns" exec mtu-client -- cat /sys/class/net/eth0/mtu)
server_mtu=$(k -n "$ns" exec mtu-server -- cat /sys/class/net/eth0/mtu)
msg=$(printf '%08000d' 0)
echoed=$(k -n "$ns" exec mtu-client -- wget -qO- -T 10 "http://$(pod_ip mtu-server):8080/echo?msg=$msg" 2>/dev/null | wc -c | tr -d ' ')
if [ "$client_mtu" != $((node_mtu - 36)) ] || [ "$server_mtu" != "$client_mtu" ] || [ "$echoed" != 8000 ]; then
    fail "Pod MTU leaves room for the overlay" "node MTU $node_mtu, pod MTUs $client_mtu and $server_mtu, $echoed of 8000 bytes echoed"
fi
pass "Pod MTU leaves room for the overlay" "no mtu setting, node eth0 MTU $node_mtu: mtu-client ($w1) and mtu-server ($w2) got MTU $client_mtu; an 8,000-byte request to mtu-server's /echo came back whole ($echoed bytes)"

by_name=$(fetch client-a "http://server-b.$ns:8080/hostname")
from_node=$(docker exec "$w1" curl -s -m 5 "http://$sb_ip:8080/clientip" || echo "(no answer)")
by_node_port=$(outside "http://$w1_ip:30082/clientip")
if [ "$by_name" != server-b ] || [ "${from_node%:*}" != "$w1_overlay" ] || [ "${by_node_port%:*}" != "$w1_overlay" ]; then
    fail "Services work over the overlay" "client-a -> server-b.$ns: $by_name; $w1 -> server-b: $from_node; test VM -> $w1_ip:30082: $by_node_port"
fi
pass "Services work over the overlay" "client-a ($w1) -> server-b.$ns:8080 answered $by_name from $w2; $w1 itself reached server-b, which saw ${from_node%:*}, $w1's overlay address; the test VM -> $w1_ip:30082 (solo's NodePort, backend on $w2) answered, server-b saw ${by_node_port%:*}"

policy overlay-b '  podSelector: {matchLabels: {app: server-b}}
  policyTypes: [Ingress]
  ingress: [{from: [{podSelector: {matchLabels: {role: client}}}]}]'
retry 20 refused mtu-client "http://$sb_ip:8080/hostname" || fail "Policies hold over the overlay" "mtu-client (no role) still reaches server-b"
got=$(fetch client-a "http://$sb_ip:8080/hostname")
[ "$got" = server-b ] || fail "Policies hold over the overlay" "client-a (role=client) -> server-b got '$got'"
k -n "$ns" delete networkpolicy overlay-b --wait=true >/dev/null
retry 20 reaches mtu-client "http://$sb_ip:8080/hostname" || fail "Policies hold over the overlay" "mtu-client cannot reach server-b after the policy went"
pass "Policies hold over the overlay" "server-b ($w2) allows ingress from role=client only: client-a ($w1, role=client) got $got, mtu-client ($w1, no role) got no answer; without the policy mtu-client reached it"

spoof_src="${w1_cidr%.*/*}.250"
w1_pid=$(docker inspect -f '{{.State.Pid}}' "$w1")
sudo nsenter --target "$w1_pid" --net python3 "$dir/tests/e2e/frames.py" - geneve 40201 "$w2_ip" "$spoof_src" "$sb_ip" >/dev/null
python3 "$dir/tests/e2e/frames.py" - geneve 40202 "$w2_ip" "$spoof_src" "$sb_ip" >/dev/null
inner_seen() { "$cli" observe --port "$1" --last 1000 2>/dev/null | awk -v n="$w2" -v s="$spoof_src:$1" 'NR > 1 && $2 == n && $4 == s { print $3 }' | sort -u; }
from_node_seen() { [ "$(inner_seen 40201)" = ingress ]; }
retry 20 from_node_seen || fail "Only nodes send into the overlay" "the Geneve packet from $w1 was not observed on $w2: $(inner_seen 40201)"
sleep 2
from_vm=$(inner_seen 40202)
[ -z "$from_vm" ] || fail "Only nodes send into the overlay" "the Geneve packet from the test VM was observed on $w2: $from_vm"
pass "Only nodes send into the overlay" "Geneve to $w2_ip:6081 carrying UDP $spoof_src -> server-b:8081: sent from $w1, observed on $w2 as ingress to server-b (source port 40201); sent from the test VM ($vm_ip), not observed (40202)"

ip6_rules=$(docker exec "$w2" nft list table ip6 plexus 2>&1 | tr -s ' \t\n' ' ')
ip4_rules=$(docker exec "$w2" nft list table ip plexus 2>&1 | tr -s ' \t\n' ' ')
case "$ip6_rules" in
    *"hook input"*"udp dport 6081 drop"*) ;;
    *) fail "Geneve over IPv6 is dropped" "ip6 plexus on $w2: $ip6_rules" ;;
esac
case "$ip4_rules" in
    *"iifname"*) fail "Geneve over IPv6 is dropped" "the IPv4 filter on $w2 is limited to an interface: $ip4_rules" ;;
    *"udp dport 6081 ip saddr != {"*"} drop"*) ;;
    *) fail "Geneve over IPv6 is dropped" "ip plexus on $w2: $ip4_rules" ;;
esac
pass "Geneve over IPv6 is dropped" "$w2: table ip6 plexus has an input chain with 'udp dport 6081 drop'; table ip plexus drops 'udp dport 6081' from other sources than the nodes on any interface, decapsulated packets included"

web1=$(pod_ip web-1)
web1_reached() { [ "$(fetch client-b "http://$web1:8080/hostname")" = web-1 ]; }
web1_reached || fail "The overlay device is created again" "client-b ($w2) cannot reach web-1 ($w1) before the test"
docker exec "$w1" ip link del plexus-geneve
deleted=$(date +%s)
recreated() { docker exec "$w1" ip link show plexus-geneve >/dev/null 2>&1 && web1_reached; }
retry 90 recreated || fail "The overlay device is created again" "plexus-geneve on $w1: $(docker exec "$w1" ip -br link show plexus-geneve 2>&1); client-b -> web-1: $(fetch client-b "http://$web1:8080/hostname")"
pass "The overlay device is created again" "plexus-geneve deleted on $w1: the agent created it again and client-b ($w2) reached web-1 ($w1) $(($(date +%s) - deleted)) s later"

sudo nft delete table bridge plexus-e2e
underlay_filtered=false
k -n kube-system set env ds/plexus-agent -c agent PLEXUS_ROUTING=native PLEXUS_MTU=1400 >/dev/null
k -n kube-system rollout status ds/plexus-agent --timeout=180s >/dev/null
k wait --for=condition=Ready nodes --all --timeout=120s >/dev/null
device_gone() { ! docker exec "$w1" ip link show plexus-geneve >/dev/null 2>&1; }
retry 60 device_gone || fail "Switching back to native routing removes the overlay" "plexus-geneve is still on $w1"
routes=$(docker exec "$w1" ip -4 route show proto 112)
echo "$routes" | grep -q "^$w2_cidr via $w2_ip " || fail "Switching back to native routing removes the overlay" "routes on $w1: $routes"
retry 30 over || fail "Switching back to native routing removes the overlay" "client-a -> server-b got no answer with native routing"
geneve_on=false
pass "Switching back to native routing removes the overlay" "bridge filter removed, agents back on routing.mode=native: plexus-geneve gone from $w1, $w2_cidr via $w2_ip again, client-a -> server-b answered"

echo "== WireGuard"
# The bridge drops pod addresses between the nodes again; only WireGuard may carry them.
agent_pod() { k -n kube-system get pods -l app.kubernetes.io/name=plexus-agent --field-selector "spec.nodeName=$1" -o jsonpath='{.items[0].metadata.name}'; }
restarts() { k -n kube-system get pod "$(agent_pod "$1")" -o jsonpath='{.status.containerStatuses[?(@.name=="agent")].restartCount}'; }
wg_key() { k get node "$1" -o jsonpath='{.metadata.annotations.plexus\.andreibadescu\.com/wireguard-public-key}'; }
wg_mtu() { docker exec "$1" cat /sys/class/net/plexus-wg/mtu 2>/dev/null || echo none; }
underlay_filtered=true
underlay_filter
refused client-a "http://$sb_ip:8080/hostname" || fail "Pods connect across nodes through WireGuard" "client-a reached server-b natively while the test VM drops pod addresses between the nodes"

# Switched by hand, without the chart's permission to patch nodes/status.
wireguard_on=true
k -n kube-system set env ds/plexus-agent -c agent PLEXUS_ROUTING=wireguard PLEXUS_MTU- >/dev/null
denied_line=
denied() {
    for p in $(k -n kube-system get pods -l app.kubernetes.io/name=plexus-agent -o name); do
        denied_line=$({ k -n kube-system logs "$p" -c agent --previous 2>/dev/null; k -n kube-system logs "$p" -c agent 2>/dev/null; } |
            grep -m1 'cannot publish the WireGuard key' | grep -o '"message":"[^"]*' | cut -c12-)
        [ -z "$denied_line" ] || { denied_pod=${p#pod/}; return 0; }
    done
    return 1
}
retry 120 denied || fail "Without permission to publish its key the agent stops" "no agent logged that it cannot publish its key"
k apply -f "$dir/plexus-wireguard.yaml" >/dev/null
k -n kube-system rollout restart ds/plexus-agent >/dev/null
k -n kube-system rollout status ds/plexus-agent --timeout=300s >/dev/null
k wait --for=condition=Ready nodes --all --timeout=120s >/dev/null
pass "Without permission to publish its key the agent stops" "PLEXUS_ROUTING=wireguard set on the DaemonSet alone: $denied_pod exited with '$(echo "$denied_line" | cut -c1-220)'; with the WireGuard manifest's ClusterRole (patch on nodes/status) every agent rolled out and 3 nodes are Ready"

retry 60 over || fail "Pods connect across nodes through WireGuard" "client-a -> server-b got no answer with routing.mode=wireguard"
got=$(fetch client-a "http://$sb_ip:8080/clientip")
[ "${got%:*}" = "$(pod_ip client-a)" ] || fail "Pods connect across nodes through WireGuard" "server-b saw $got"
pass "Pods connect across nodes through WireGuard" "the test VM's bridge drops pod addresses between the nodes: client-a ($w1) -> server-b ($w2) got no answer natively; with routing.mode=wireguard server-b answered and saw ${got%:*}, client-a's own address"

routes=$(docker exec "$w1" ip -4 route show proto 112)
for n in "$cp" "$w2"; do
    line=$(echo "$routes" | grep "^$(node_cidr "$n") ")
    case "$line" in
        *"dev plexus-wg scope link src $w1_overlay"*) ;;
        *) fail "Routes go through WireGuard" "route to $n on $w1: ${line:-none}; all: $routes" ;;
    esac
done
device=$(docker exec "$w1" ip -4 -o addr show dev plexus-wg | awk '{ print $4 }')
kind=$(docker exec "$w1" ip -d -o link show plexus-wg | grep -o ' wireguard ' | tr -d ' ')
# 51871 is CA9F in /proc/net/udp.
listening=$(docker exec "$w1" awk '$2 ~ /:CA9F$/ { n++ } END { print n + 0 }' /proc/net/udp)
mode=$("$cli" routes | awk -v n="$w1" -v d="$w2_cidr" '$1 == n && $2 == d { print $3, $4 }')
keys=
for n in "$cp" "$w1" "$w2"; do
    key=$(wg_key "$n")
    [ "${#key}" = 44 ] || fail "Routes go through WireGuard" "$n's key annotation: '$key'"
    keys="$keys $n=$(echo "$key" | cut -c1-8)…"
done
if [ "$device" != "$w1_overlay/32" ] || [ "$kind" != wireguard ] || [ "$listening" -lt 1 ] || [ "$mode" != "$w2_ip wireguard" ]; then
    fail "Routes go through WireGuard" "plexus-wg on $w1: '$device', kind '$kind', $listening UDP sockets on 51871; plexus routes: '$mode'"
fi
pass "Routes go through WireGuard" "$w1: $(echo "$routes" | grep "^$w2_cidr " | tr -s ' '); plexus-wg is a wireguard device holding $device, listening on UDP 51871; node annotations:$keys; plexus routes: $w1 -> $w2_cidr via $mode"

w2_ifindex=$(docker exec "$w2" cat /sys/class/net/eth0/iflink)
w2_veth=$(ip -o link | awk -F': ' -v i="$w2_ifindex" '$1 == i { sub(/@.*/, "", $2); print $2 }')
marker=plexus-e2e-secret-$(date +%s)
sudo python3 "$dir/tests/e2e/frames.py" "$w2_veth" capture 6 "$marker" 51871 10.244. | tee "$dir/capture.txt" >/dev/null &
capturing=$!
sleep 1
echoed=$(fetch client-a "http://$sb_ip:8080/echo?msg=$marker")
wait "$capturing"
captured=$(cat "$dir/capture.txt")
read -r _ frames _ with_marker _ on_port _ with_pod < "$dir/capture.txt"
if [ "$echoed" != "$marker" ] || [ "$with_marker" != 0 ] || [ "$on_port" -lt 2 ] || [ "$with_pod" != 0 ]; then
    fail "Nothing crosses between the nodes in clear" "echo: '$echoed'; capture on $w2_veth ($w2's link to the bridge): $captured"
fi
pass "Nothing crosses between the nodes in clear" "client-a ($w1) sent '$marker' to server-b ($w2)'s /echo and got it back; 6 s of $w2_veth, $w2's link to the bridge: $frames frames, $on_port UDP from or to port 51871, $with_marker holding the marker, $with_pod with a 10.244. address"

k -n "$ns" delete pod mtu-server mtu-client --wait=true >/dev/null
server mtu-server "$w2"
pod mtu-client "$w1" '"pause"'
k -n "$ns" wait --for=condition=Ready pod/mtu-server pod/mtu-client --timeout=120s >/dev/null
client_mtu=$(k -n "$ns" exec mtu-client -- cat /sys/class/net/eth0/mtu)
server_mtu=$(k -n "$ns" exec mtu-server -- cat /sys/class/net/eth0/mtu)
echoed=$(k -n "$ns" exec mtu-client -- wget -qO- -T 10 "http://$(pod_ip mtu-server):8080/echo?msg=$msg" 2>/dev/null | wc -c | tr -d ' ')
if [ "$client_mtu" != $((node_mtu - 60)) ] || [ "$server_mtu" != "$client_mtu" ] || [ "$echoed" != 8000 ]; then
    fail "Pod MTU leaves room for WireGuard" "node MTU $node_mtu, pod MTUs $client_mtu and $server_mtu, $echoed of 8000 bytes echoed"
fi
pass "Pod MTU leaves room for WireGuard" "no mtu setting, node eth0 MTU $node_mtu: mtu-client ($w1) and mtu-server ($w2) got MTU $client_mtu; an 8,000-byte request to mtu-server's /echo came back whole ($echoed bytes)"

by_name=$(fetch client-a "http://server-b.$ns:8080/hostname")
from_node=$(docker exec "$w1" curl -s -m 5 "http://$sb_ip:8080/clientip" || echo "(no answer)")
by_node_port=$(outside "http://$w1_ip:30082/clientip")
if [ "$by_name" != server-b ] || [ "${from_node%:*}" != "$w1_overlay" ] || [ "${by_node_port%:*}" != "$w1_overlay" ]; then
    fail "Services and the node work through WireGuard" "client-a -> server-b.$ns: $by_name; $w1 -> server-b: $from_node; test VM -> $w1_ip:30082: $by_node_port"
fi
pass "Services and the node work through WireGuard" "client-a ($w1) -> server-b.$ns:8080 answered $by_name from $w2; $w1 itself reached server-b, which saw ${from_node%:*}, $w1's WireGuard address; the test VM -> $w1_ip:30082 (solo's NodePort, backend on $w2) answered, server-b saw ${by_node_port%:*}"

peers_before=$(metric "$w1" plexus_wireguard_peers)
w2_agent_id=$(docker exec "$w2" crictl ps --name '^agent$' --label io.kubernetes.pod.namespace=kube-system --state running -q | head -1)
w2_agent_pid=$(docker exec "$w2" crictl inspect --output go-template --template '{{.info.pid}}' "$w2_agent_id")
paused_w2=$w2_agent_pid
drops_before=$(underlay_drops)
docker exec "$w2" kill -STOP "$w2_agent_pid"
k annotate node "$w2" plexus.andreibadescu.com/wireguard-public-key- >/dev/null
one_peer() { [ "$(metric "$w1" plexus_wireguard_peers)" = 1 ]; }
retry 30 one_peer || fail "A node without a key gets nothing in clear" "$w1 still counts $(metric "$w1" plexus_wireguard_peers) peers after $w2's key was removed"
peers_without=$(metric "$w1" plexus_wireguard_peers)
withdrawn=$(fetch client-a "http://$sb_ip:8080/hostname")
drops_after=$(underlay_drops)
docker exec "$w2" kill -CONT "$w2_agent_pid"
paused_w2=
[ "$withdrawn" = "(no answer)" ] || fail "A node without a key gets nothing in clear" "client-a -> server-b answered '$withdrawn' without $w2's key"
[ "$drops_after" = "$drops_before" ] || fail "A node without a key gets nothing in clear" "the bridge dropped $((drops_after - drops_before)) frames with pod addresses: they were sent in clear"
republished() { [ "${#w2_key}" = 44 ] || w2_key=$(wg_key "$w2"); [ "${#w2_key}" = 44 ] && over; }
w2_key=
retry 90 republished || fail "A node without a key gets nothing in clear" "$w2's key: '$(wg_key "$w2")'; client-a -> server-b: $(fetch client-a "http://$sb_ip:8080/hostname")"
pass "A node without a key gets nothing in clear" "$w2's agent paused and its key annotation removed: $w1 dropped it as a peer, client-a -> server-b got $withdrawn and the bridge's pod address drops stayed at $drops_after; once $w2's agent ran again its key was back and server-b answered"
if [ "$peers_before" != 2 ] || [ "$peers_without" != 1 ]; then
    fail "WireGuard metrics are exposed" "$w1 counted $peers_before peers, then $peers_without"
fi
two_peers() { [ "$(metric "$w1" plexus_wireguard_peers)" = 2 ]; }
retry 30 two_peers || fail "WireGuard metrics are exposed" "$w1 counts $(metric "$w1" plexus_wireguard_peers) peers after $w2 published again"
pass "WireGuard metrics are exposed" "$w1 /metrics: plexus_wireguard_peers $peers_before; with $w2's key removed $peers_without; published again 2"

w1_key=$(wg_key "$w1")
web1_reached || fail "The WireGuard device is created again" "client-b ($w2) cannot reach web-1 ($w1) before the test"
docker exec "$w1" ip link del plexus-wg
deleted=$(date +%s)
wg_back() { docker exec "$w1" ip link show plexus-wg >/dev/null 2>&1 && web1_reached; }
retry 90 wg_back || fail "The WireGuard device is created again" "plexus-wg on $w1: $(docker exec "$w1" ip -br link show plexus-wg 2>&1); client-b -> web-1: $(fetch client-b "http://$web1:8080/hostname")"
took=$(($(date +%s) - deleted))
[ "$(wg_key "$w1")" = "$w1_key" ] || fail "The WireGuard device is created again" "$w1's key changed from $w1_key to $(wg_key "$w1")"
pass "The WireGuard device is created again" "plexus-wg deleted on $w1: the agent created it again, client-b ($w2) reached web-1 ($w1) $took s later, and $w1's public key stayed $(echo "$w1_key" | cut -c1-8)…"

restarts_before=$(restarts "$w1")
mtu_changed=true
docker exec "$w1" ip link set eth0 mtu 1400
restarted_for() { [ "$(restarts "$w1")" -gt "$restarts_before" ] && [ "$(wg_mtu "$w1")" = "$1" ]; }
retry 120 restarted_for 1340 || fail "A changed interface MTU restarts the agent" "eth0 MTU 1400 on $w1: $(restarts "$w1") restarts (was $restarts_before), plexus-wg MTU $(wg_mtu "$w1")"
restarts_mid=$(restarts "$w1")
docker exec "$w1" ip link set eth0 mtu "$node_mtu"
mtu_changed=false
restarts_before=$restarts_mid
retry 120 restarted_for $((node_mtu - 60)) || fail "A changed interface MTU restarts the agent" "eth0 MTU back to $node_mtu on $w1: plexus-wg MTU $(wg_mtu "$w1")"
k wait --for=condition=Ready nodes --all --timeout=120s >/dev/null
retry 30 over || fail "A changed interface MTU restarts the agent" "client-a -> server-b got no answer after the MTU changes"
pass "A changed interface MTU restarts the agent" "$w1's eth0 MTU set to 1400: its agent restarted and plexus-wg got MTU 1340; back to $node_mtu: restarted again, MTU $((node_mtu - 60)), client-a -> server-b answered"

# The agents' writes. The WireGuard ClusterRole lets the agent's service account patch every
# node's status; the chart's admission policy keeps each agent to its own node's key. The
# tokens come from the API as the kubelet gets them: one bound to w1's agent pod, which names
# w1, and one bound to nothing. They are used without the administrator's certificate.
agent_sa=system:serviceaccount:kube-system:plexus
wg_annotation=plexus.andreibadescu.com/wireguard-public-key
fake=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=
k get validatingadmissionpolicy plexus-agent-nodes >/dev/null || fail "An agent publishes its own node's key" "no admission policy plexus-agent-nodes"
can_any=$(k auth can-i patch nodes --subresource status --as="$agent_sa" 2>/dev/null || true)
[ "$can_any" = yes ] || fail "An agent cannot change another node's key" "RBAC: can-i patch nodes/status as $agent_sa: $can_any"
w1_agent=$(agent_pod "$w1")
bound=$(k -n kube-system create token plexus --bound-object-kind Pod --bound-object-name "$w1_agent" --duration 10m)
unbound=$(k -n kube-system create token plexus --duration 10m)
k config view --raw --minify -o jsonpath='{.clusters[0].cluster.certificate-authority-data}' | base64 -d > "$dir/ca.crt"
server=$(k config view --minify -o jsonpath='{.clusters[0].cluster.server}')
node_writes=true
# as TOKEN NODE PATCH: a merge patch of NODE through nodes/status with only TOKEN, straight to
# the API (kubectl patch reads the node first, which the agent may not); prints the HTTP
# status and the answer.
as() {
    curl -s -o "$dir/answer.json" -w '%{http_code}' --cacert "$dir/ca.crt" -H "Authorization: Bearer $1" \
        -H "Content-Type: application/merge-patch+json" -X PATCH --data "$3" "$server/api/v1/nodes/$2/status" || true
    printf " %s" "$(cat "$dir/answer.json" 2>/dev/null)"
}
# said ANSWER: the policy's message in a denial.
said() { printf '%s\n' "$1" | sed -n 's/.*denied request: \(.*\)",$/\1/p' | head -1; }
annotation() { printf '{"metadata":{"annotations":{"%s":"%s"}}}' "$1" "$2"; }
# denied_by ANSWER MESSAGE: the policy refused the request with MESSAGE.
denied_by() { case "$1" in *"ValidatingAdmissionPolicy 'plexus-agent-nodes'"*"denied request"*"$2"*) true ;; *) false ;; esac; }
w1_key=$(wg_key "$w1")
w2_key=$(wg_key "$w2")

own=$(as "$bound" "$w1" "$(annotation "$wg_annotation" "$fake")")
[ "${own%% *}" = 200 ] || fail "An agent publishes its own node's key" "w1's agent token setting w1's key: $own"
restored() { [ "$(wg_key "$w1")" = "$w1_key" ]; }
retry 30 restored || fail "An agent publishes its own node's key" "$w1's key stayed $(wg_key "$w1") after the test set it"
retry 60 web1_reached || fail "An agent publishes its own node's key" "client-b ($w2) cannot reach web-1 ($w1) after $w1's agent put its key back"
pass "An agent publishes its own node's key" "a token bound to $w1_agent set $w1's key annotation to $(echo "$fake" | cut -c1-8)…: HTTP ${own%% *}; $w1's agent put back $(echo "$w1_key" | cut -c1-8)… and client-b ($w2) reached web-1 ($w1)"

other_node=$(as "$bound" "$w2" "$(annotation "$wg_annotation" "$fake")")
denied_by "$other_node" "the plexus agent of node $w1 may only change that node, not $w2" || fail "An agent cannot change another node's key" "w1's agent token setting w2's key: $other_node"
[ "$(wg_key "$w2")" = "$w2_key" ] || fail "An agent cannot change another node's key" "$w2's key changed to $(wg_key "$w2")"
pass "An agent cannot change another node's key" "RBAC allows $agent_sa to patch nodes/status ($can_any), but a token bound to $w1_agent setting $w2's key annotation got '$(said "$other_node")'; $w2's key stayed $(echo "$w2_key" | cut -c1-8)…"

moved='{"status":{"addresses":[{"type":"InternalIP","address":"172.18.0.99"}]}}'
own_addr=$(as "$bound" "$w1" "$moved")
other_addr=$(as "$bound" "$w2" "$moved")
denied_by "$own_addr" "may not change status.addresses" || fail "An agent cannot change node addresses" "w1's agent token replacing w1's addresses: $own_addr"
denied_by "$other_addr" "may only change that node, not $w2" || fail "An agent cannot change node addresses" "w1's agent token replacing w2's addresses: $other_addr"
if [ "$(node_ip "$w1")" != "$w1_ip" ] || [ "$(node_ip "$w2")" != "$w2_ip" ]; then
    fail "An agent cannot change node addresses" "InternalIPs now $(node_ip "$w1") and $(node_ip "$w2")"
fi
pass "An agent cannot change node addresses" "a token bound to $w1_agent replacing status.addresses with 172.18.0.99: on $w1 '$(said "$own_addr")', on $w2 '$(said "$other_addr")'; InternalIPs stayed $w1_ip and $w2_ip"

extra=$(as "$bound" "$w1" "$(annotation plexus.dev/e2e x)")
label=$(as "$bound" "$w1" '{"metadata":{"labels":{"plexus.dev/e2e":"x"}}}')
bad=$(as "$bound" "$w1" "$(annotation "$wg_annotation" not-a-key)")
denied_by "$extra" "not other annotations" || fail "An agent cannot change anything else on its node" "another annotation: $extra"
denied_by "$label" "not the node's status, spec, labels" || fail "An agent cannot change anything else on its node" "a label: $label"
denied_by "$bad" "must hold a WireGuard public key" || fail "An agent cannot change anything else on its node" "a malformed key: $bad"
left=$(k get node "$w1" -o jsonpath='{.metadata.annotations.plexus\.dev/e2e}{.metadata.labels.plexus\.dev/e2e}')
if [ -n "$left" ] || [ "$(wg_key "$w1")" != "$w1_key" ]; then
    fail "An agent cannot change anything else on its node" "$w1 has '$left' and key $(wg_key "$w1")"
fi
pass "An agent cannot change anything else on its node" "a token bound to $w1_agent on $w1: another annotation '$(said "$extra")'; a label '$(said "$label" | cut -c1-60)…'; key 'not-a-key' '$(said "$bad")'; $w1 unchanged"

nobody=$(as "$unbound" "$w1" "$(annotation "$wg_annotation" "$fake")")
denied_by "$nobody" "the plexus agent's token names no node" || fail "A token bound to no node is refused" "an unbound token setting w1's key: $nobody"
[ "$(wg_key "$w1")" = "$w1_key" ] || fail "A token bound to no node is refused" "$w1's key changed to $(wg_key "$w1")"
rm -f "$dir/ca.crt" "$dir/answer.json"
node_writes=false
pass "A token bound to no node is refused" "a token of $agent_sa bound to no object setting $w1's key annotation: '$(said "$nobody" | cut -c1-90)…'; $w1's key unchanged"

sudo nft delete table bridge plexus-e2e
underlay_filtered=false
k apply -f "$dir/plexus.yaml" >/dev/null
k -n kube-system rollout status ds/plexus-agent --timeout=240s >/dev/null
k wait --for=condition=Ready nodes --all --timeout=120s >/dev/null
wg_gone() { ! docker exec "$w1" ip link show plexus-wg >/dev/null 2>&1; }
retry 60 wg_gone || fail "Switching back to native routing removes WireGuard" "plexus-wg is still on $w1"
routes=$(docker exec "$w1" ip -4 route show proto 112)
echo "$routes" | grep -q "^$w2_cidr via $w2_ip " || fail "Switching back to native routing removes WireGuard" "routes on $w1: $routes"
retry 30 over || fail "Switching back to native routing removes WireGuard" "client-a -> server-b got no answer with native routing"
k get clusterrole plexus -o yaml | grep -q 'nodes/status' && fail "Switching back to native routing removes WireGuard" "the ClusterRole still allows nodes/status"
wireguard_on=false
pass "Switching back to native routing removes WireGuard" "bridge filter removed, the native manifest applied: plexus-wg gone from $w1, $w2_cidr via $w2_ip again, client-a -> server-b answered, the ClusterRole no longer has nodes/status"

echo "== BGP"
# An FRR router on the nodes' network accepts every node as a passive eBGP neighbour (the
# nodes in AS 64513, the router in AS 64512) and installs the routes it learns.
frr=quay.io/frrouting/frr:10.7.1@sha256:e995beaa50fdc9edb35eadcfefa29b7f062cc06f2b812613789b68fa541554d2
router=plexus-e2e-router
mkdir -p "$dir/frr"
cat > "$dir/frr/frr.conf" <<FRR
frr defaults datacenter
hostname $router
log stdout
!
router bgp 64512
 no bgp ebgp-requires-policy
 bgp graceful-restart
 bgp bestpath as-path multipath-relax
 neighbor nodes peer-group
 neighbor nodes remote-as 64513
 neighbor nodes passive
 neighbor $(node_ip "$cp") peer-group nodes
 neighbor $(node_ip "$w1") peer-group nodes
 neighbor $(node_ip "$w2") peer-group nodes
 address-family ipv4 unicast
  maximum-paths 8
 exit-address-family
!
FRR
docker rm -f "$router" >/dev/null 2>&1 || true
router_on=true
docker pull -q "$frr" >/dev/null
# FRR's daemons refuse to start without these capabilities.
docker create --name "$router" --network kind --cap-add NET_ADMIN --cap-add NET_RAW --cap-add SYS_ADMIN "$frr" >/dev/null
docker cp "$router:/etc/frr/daemons" "$dir/frr/daemons"
sed -i 's/^bgpd=no/bgpd=yes/' "$dir/frr/daemons"
docker cp "$dir/frr/daemons" "$router:/etc/frr/daemons"
docker cp "$dir/frr/frr.conf" "$router:/etc/frr/frr.conf"
: > "$dir/frr/vtysh.conf"
docker cp "$dir/frr/vtysh.conf" "$router:/etc/frr/vtysh.conf"
docker start "$router" >/dev/null
router_ip=$(docker inspect -f '{{.NetworkSettings.Networks.kind.IPAddress}}' "$router")
vtysh() { docker exec "$router" vtysh -c "$1"; }
from_router() { docker exec "$router" wget -qO- -T "${2:-5}" "$1" 2>/dev/null || echo "(no answer)"; }
# established: how many of the router's sessions are established.
established() {
    vtysh 'show bgp ipv4 unicast summary json' 2>/dev/null |
        python3 -c 'import json, sys; print(sum(p.get("state") == "Established" for p in json.load(sys.stdin).get("peers", {}).values()))' 2>/dev/null || echo 0
}
# bgp_route CIDR: the router's kernel route to CIDR.
bgp_route() { docker exec "$router" ip -4 route show "$1" proto bgp; }
before=$(from_router "http://$sb_ip:8080/clientip" 3)
[ "$before" = "(no answer)" ] || fail "Machines outside the cluster reach pods by their addresses" "the router reached server-b before BGP: $before"

bgp_on=true
k -n kube-system set env ds/plexus-agent -c agent PLEXUS_BGP_ASN=64513 "PLEXUS_BGP_PEERS=64512@$router_ip" >/dev/null
k -n kube-system rollout status ds/plexus-agent --timeout=240s >/dev/null
k wait --for=condition=Ready nodes --all --timeout=120s >/dev/null
all_routes() {
    [ "$(established)" = 3 ] || return 1
    for n in "$cp" "$w1" "$w2"; do
        bgp_route "$(node_cidr "$n")" | grep -q " via $(node_ip "$n") " || return 1
    done
}
retry 90 all_routes || fail "Routers learn every node's pod CIDR" "router: $(established) sessions established; routes: $(docker exec "$router" ip -4 route show proto bgp | tr '\n' ';')"
learned=$(docker exec "$router" ip -4 route show proto bgp | sed -E 's/^([^ ]+) .* via ([^ ]+) .*/\1 via \2/' | sort | paste -sd';' - | sed 's/;/; /g')
pass "Routers learn every node's pod CIDR" "the agents speak BGP as AS 64513 to the FRR router $router_ip (AS 64512, the nodes as passive neighbours): 3 sessions established; its kernel routes: $learned"

got=$(from_router "http://$sb_ip:8080/clientip")
[ "${got%:*}" = "$router_ip" ] || fail "Machines outside the cluster reach pods by their addresses" "the router -> server-b ($sb_ip): $got"
pass "Machines outside the cluster reach pods by their addresses" "before BGP the router got no answer from server-b ($sb_ip); with BGP server-b answered and saw ${got%:*}, the router's own address"

sessions=$("$cli" bgp -o json)
cli_rows=$(echo "$sessions" | python3 -c '
import json, sys
rows = json.load(sys.stdin)
print(len(rows), sum(r["state"] == "established" for r in rows), ",".join(sorted({r["peer"] for r in rows})), ",".join(sorted(a for r in rows for a in r["announced"])))')
"$cli" bgp >/dev/null || fail "The CLI lists BGP sessions" "plexus bgp exited $? with every session established: $sessions"
read -r rows up peers announced <<ROWS
$cli_rows
ROWS
expected_cidrs=$(for n in "$cp" "$w1" "$w2"; do node_cidr "$n"; echo; done | sort | paste -sd, -)
if [ "$rows" != 3 ] || [ "$up" != 3 ] || [ "$peers" != "$router_ip:179" ] || [ "$announced" != "$expected_cidrs" ]; then
    fail "The CLI lists BGP sessions" "plexus bgp: $cli_rows; expected 3 established sessions with $router_ip:179 announcing $expected_cidrs"
fi
session_up="plexus_bgp_session_up{peer=\"$router_ip:179\"}"
up_before=$(metric "$w1" "$session_up")

# Graceful restart: the router keeps w1's route while w1's agent restarts.
w1_agent=$(agent_pod "$w1")
docker exec "$router" sh -c "ok=0; failed=0; end=\$((\$(date +%s) + 40)); while [ \$(date +%s) -lt \$end ]; do if wget -qO- -T 2 http://$web1:8080/hostname >/dev/null 2>&1; then ok=\$((ok + 1)); else failed=\$((failed + 1)); fi; sleep 0.5; done; echo \$ok \$failed" > "$dir/probe.txt" &
probing=$!
sleep 3
k -n kube-system delete pod "$w1_agent" --wait=false >/dev/null
went_down=false
saw_stale=false
replaced() { [ "$(agent_pod "$w1")" != "$w1_agent" ] && k -n kube-system wait --for=condition=Ready "pod/$(agent_pod "$w1")" --timeout=5s >/dev/null 2>&1; }
# peer_up NODE_IP: seconds the router's session with that node has been up.
peer_up() {
    vtysh 'show bgp ipv4 unicast summary json' 2>/dev/null |
        python3 -c 'import json, sys; print(json.load(sys.stdin)["peers"][sys.argv[1]].get("peerUptimeMsec", 0) // 1000)' "$1" 2>/dev/null || echo -1
}
deleted_at=$(date +%s)
watch_restart() {
    [ "$(established)" = 3 ] || went_down=true
    vtysh "show bgp ipv4 unicast $(node_cidr "$w1") json" 2>/dev/null | grep -q '"stale":true' && saw_stale=true
    up_for=$(peer_up "$w1_ip")
    replaced && [ "$(established)" = 3 ] && [ "$up_for" -ge 0 ] && [ "$up_for" -le $(($(date +%s) - deleted_at)) ]
}
retry 60 watch_restart || fail "Routes stay while the agent restarts" "w1's agent replaced: $(replaced && echo yes || echo no); established: $(established); the session with $w1 up for $(peer_up "$w1_ip") s, the agent deleted $(($(date +%s) - deleted_at)) s ago"
wait "$probing"
read -r probes_ok probes_failed < "$dir/probe.txt"
not_stale() { ! vtysh "show bgp ipv4 unicast $(node_cidr "$w1") json" | grep -q '"stale":true'; }
retry 30 not_stale || fail "Routes stay while the agent restarts" "$w1's route is still stale at the router"
if [ "$probes_failed" != 0 ] || [ "$probes_ok" -lt 40 ]; then
    fail "Routes stay while the agent restarts" "the router's requests to web-1 ($w1) during the restart: $probes_ok answered, $probes_failed not"
fi
pass "Routes stay while the agent restarts" "$w1's agent pod deleted while the router requested web-1 ($web1) every 0.5 s for 40 s: $probes_ok answered, $probes_failed not; the router's session with $w1 came back (up for $up_for s; seen down: $went_down, stale route seen: $saw_stale), and the route is no longer stale"

echo "== BGP: Service addresses, peers per node"
# Peers chosen by a node label, and Service addresses in 198.51.100.0/24: solo's external IP
# (cluster policy, its only backend server-b on w2), a load-balancer IP with a local policy
# and one outside the block. Nothing assigns load-balancer IPs in kind: the test writes them
# into the Services' status, as a load-balancer IP allocator would.
selector=plexus.dev/e2e-bgp
lb_ip=198.51.100.81
out_ip=203.0.113.81
bgp_labels=true
k label node "$cp" "$w1" "$w2" "$selector=on" --overwrite >/dev/null
k apply -f - >/dev/null <<YAML
apiVersion: v1
kind: Service
metadata: {name: lb-local, namespace: $ns}
spec:
  type: LoadBalancer
  externalTrafficPolicy: Local
  selector: {app: server-b}
  ports: [{port: 8080}]
---
apiVersion: v1
kind: Service
metadata: {name: lb-outside, namespace: $ns}
spec:
  type: LoadBalancer
  selector: {app: server-b}
  ports: [{port: 8080}]
YAML
lb_status() { k -n "$ns" patch service "$1" --subresource status --type merge -p "{\"status\":{\"loadBalancer\":{\"ingress\":$2}}}" >/dev/null; }
lb_status lb-local "[{\"ip\":\"$lb_ip\"}]"
lb_status lb-outside "[{\"ip\":\"$out_ip\"}]"
k -n kube-system set env ds/plexus-agent -c agent "PLEXUS_BGP_PEERS=64512@$router_ip;$selector=on" PLEXUS_BGP_SERVICE_IPS=198.51.100.0/24 >/dev/null
k -n kube-system rollout status ds/plexus-agent --timeout=240s >/dev/null
k wait --for=condition=Ready nodes --all --timeout=120s >/dev/null
# hops CIDR: the router's next hops for CIDR, sorted.
hops() { bgp_route "$1" | grep -o 'via [0-9.]*' | awk '{ print $2 }' | sort | paste -sd, -; }
all_ips=$(for n in "$cp" "$w1" "$w2"; do node_ip "$n"; echo; done | sort | paste -sd, -)
w2_only=$(node_ip "$w2")
service_routes() { all_routes && [ "$(hops "$ext_ip/32")" = "$all_ips" ] && [ "$(hops "$lb_ip/32")" = "$w2_only" ]; }
retry 90 service_routes || fail "Routers reach external IPs through every node" "established: $(established); $ext_ip via $(hops "$ext_ip/32"), $lb_ip via $(hops "$lb_ip/32"); routes: $(docker exec "$router" ip -4 route show proto bgp | tr '\n' ';')"
got=$(from_router "http://$ext_ip:8080/hostname")
[ "$got" = server-b ] || fail "Routers reach external IPs through every node" "the router -> $ext_ip:8080: $got"
pass "Routers reach external IPs through every node" "PLEXUS_BGP_SERVICE_IPS=198.51.100.0/24: the router's route to solo's external IP $ext_ip/32 has the next hops $all_ips (all three nodes, server-b only on $w2) and $ext_ip:8080 answered $got"

got=$(from_router "http://$lb_ip:8080/clientip")
[ "${got%:*}" = "$router_ip" ] || fail "Load-balancer IPs with a local policy are announced by their backends' nodes" "the router -> $lb_ip:8080/clientip: $got"
per_node=$("$cli" bgp -o json | python3 -c '
import json, sys
for r in sorted(json.load(sys.stdin), key=lambda r: r["node"]):
    print(r["node"] + "=" + "+".join(a for a in r["announced"] if a.startswith("198.51.100.")))' | paste -sd' ' -)
case "$per_node" in
    "$cp=$ext_ip/32 $w1=$ext_ip/32 $w2=$ext_ip/32+$lb_ip/32") ;;
    *) fail "Load-balancer IPs with a local policy are announced by their backends' nodes" "plexus bgp, Service addresses per node: $per_node" ;;
esac
pass "Load-balancer IPs with a local policy are announced by their backends' nodes" "lb-local (externalTrafficPolicy Local, server-b on $w2) with $lb_ip in its status: the router's route goes only via $w2_only, $lb_ip:8080 answered and server-b saw ${got%:*}, the router's own address; plexus bgp: $per_node"

outside_cli=$("$cli" bgp -o json | grep -c "$out_ip" || true)
outside_route=$(docker exec "$router" ip -4 route show "$out_ip/32")
if [ "$outside_cli" != 0 ] || [ -n "$outside_route" ]; then
    fail "Addresses outside the blocks are not announced" "lb-outside $out_ip: in plexus bgp $outside_cli times; router route: $outside_route"
fi
pass "Addresses outside the blocks are not announced" "lb-outside with $out_ip in its status, outside 198.51.100.0/24: no session announces it and the router has no route to it, while it routes $ext_ip and $lb_ip"

# The Service routes stay while w2's agent restarts.
w2_agent=$(agent_pod "$w2")
docker exec "$router" sh -c "ok=0; failed=0; end=\$((\$(date +%s) + 40)); while [ \$(date +%s) -lt \$end ]; do if wget -qO- -T 2 http://$lb_ip:8080/hostname >/dev/null 2>&1; then ok=\$((ok + 1)); else failed=\$((failed + 1)); fi; sleep 0.5; done; echo \$ok \$failed" > "$dir/probe-lb.txt" &
probing=$!
sleep 3
k -n kube-system delete pod "$w2_agent" --wait=false >/dev/null
lb_stale=false
deleted_at=$(date +%s)
w2_replaced() { [ "$(agent_pod "$w2")" != "$w2_agent" ] && k -n kube-system wait --for=condition=Ready "pod/$(agent_pod "$w2")" --timeout=5s >/dev/null 2>&1; }
watch_lb_restart() {
    vtysh "show bgp ipv4 unicast $lb_ip/32 json" 2>/dev/null | grep -q '"stale":true' && lb_stale=true
    up_for=$(peer_up "$w2_ip")
    w2_replaced && [ "$(established)" = 3 ] && [ "$up_for" -ge 0 ] && [ "$up_for" -le $(($(date +%s) - deleted_at)) ]
}
retry 60 watch_lb_restart || fail "Service routes stay while the agent restarts" "w2's agent replaced: $(w2_replaced && echo yes || echo no); established: $(established); the session with $w2 up for $(peer_up "$w2_ip") s"
wait "$probing"
read -r lb_ok lb_failed < "$dir/probe-lb.txt"
lb_fresh() { [ "$(hops "$lb_ip/32")" = "$w2_only" ] && ! vtysh "show bgp ipv4 unicast $lb_ip/32 json" | grep -q '"stale":true'; }
retry 30 lb_fresh || fail "Service routes stay while the agent restarts" "$lb_ip via $(hops "$lb_ip/32") at the router, stale: $(vtysh "show bgp ipv4 unicast $lb_ip/32 json" | grep -c '"stale":true')"
if [ "$lb_failed" != 0 ] || [ "$lb_ok" -lt 40 ]; then
    fail "Service routes stay while the agent restarts" "the router's requests to $lb_ip during the restart: $lb_ok answered, $lb_failed not"
fi
pass "Service routes stay while the agent restarts" "$w2's agent pod deleted while the router requested $lb_ip every 0.5 s for 40 s: $lb_ok answered, $lb_failed not; the session with $w2 came back (up for $up_for s; stale route seen: $lb_stale), and $lb_ip is again routed via $w2_only, not stale"

lb_status lb-local '[]'
withdrawn_at=$(date +%s)
lb_gone() { [ -z "$(docker exec "$router" ip -4 route show "$lb_ip/32")" ]; }
retry 30 lb_gone || fail "A Service address is withdrawn when it is no longer served" "the router still routes $lb_ip via $(hops "$lb_ip/32")"
took=$(($(date +%s) - withdrawn_at))
listed_lb=$("$cli" bgp -o json | grep -c "$lb_ip" || true)
[ "$listed_lb" = 0 ] || fail "A Service address is withdrawn when it is no longer served" "plexus bgp still lists $lb_ip"
[ "$(established)" = 3 ] || fail "A Service address is withdrawn when it is no longer served" "$(established) sessions established after the withdrawal"
pass "A Service address is withdrawn when it is no longer served" "lb-local's status emptied: the router's route to $lb_ip went within $took s, its 3 sessions stayed established, and plexus bgp no longer lists $lb_ip"

# The control plane loses the label: its session ends with a cease and its route goes at once.
cp_ip=$(node_ip "$cp")
cp_cidr=$(node_cidr "$cp")
cp_session_up() { docker exec "$cp" curl -sf http://localhost:9965/metrics | grep -c '^plexus_bgp_session_up' || true; }
k label node "$cp" "$selector-" >/dev/null
unlabelled_at=$(date +%s)
workers_ips=$(printf '%s\n%s\n' "$(node_ip "$w1")" "$(node_ip "$w2")" | sort | paste -sd, -)
cp_left() { [ "$(established)" = 2 ] && [ -z "$(bgp_route "$cp_cidr")" ] && [ "$(hops "$ext_ip/32")" = "$workers_ips" ]; }
retry 30 cp_left || fail "Peers are chosen per node" "established: $(established); $cp_cidr: $(bgp_route "$cp_cidr"); $ext_ip via $(hops "$ext_ip/32")"
left_after=$(($(date +%s) - unlabelled_at))
# The router's record of why the session ended: a NOTIFICATION it received, 6/3 (cease, peer
# de-configured) where it records the code.
cp_reset=$(vtysh "show bgp neighbors $cp_ip json" | python3 -c '
import json, sys
n = next(iter(json.load(sys.stdin).values()))
reset, code = n.get("lastResetDueTo", ""), n.get("lastErrorCodeSubcode")
ok = "Notification received" in reset and code in (None, "0603")
print(("ok " if ok else "bad ") + " / ".join(x for x in (reset, n.get("lastNotificationReason"), code) if x))')
case "$cp_reset" in "ok "*) cp_reset=${cp_reset#ok } ;; *) fail "Peers are chosen per node" "the router's last reset for $cp: $cp_reset" ;; esac
rows_without=$("$cli" bgp -o json | python3 -c 'import json, sys; print(",".join(sorted(r["node"] for r in json.load(sys.stdin))))')
[ "$rows_without" = "$w1,$w2" ] || fail "Peers are chosen per node" "plexus bgp rows without the label on $cp: $rows_without"
series_without=$(cp_session_up)
[ "$series_without" = 0 ] || fail "Metrics of peers no longer chosen are removed" "$cp /metrics still has $series_without plexus_bgp_session_up series"
k label node "$cp" "$selector=on" >/dev/null
cp_back() { all_routes && [ "$(hops "$ext_ip/32")" = "$all_ips" ]; }
retry 60 cp_back || fail "Peers are chosen per node" "after the label came back: established $(established); $cp_cidr: $(bgp_route "$cp_cidr")"
series_back=$(metric "$cp" "plexus_bgp_session_up{peer=\"$router_ip:179\"}")
[ "$series_back" = 1 ] || fail "Metrics of peers no longer chosen are removed" "$cp: plexus_bgp_session_up for the router is '$series_back' with the label back"
pass "Peers are chosen per node" "the only peer entry selects $selector=on: with all 3 nodes labelled the router had 3 sessions; $cp unlabelled: within $left_after s the router had 2 sessions, last reset for $cp '$cp_reset', no route to $cp_cidr (not kept stale) and $ext_ip via $w1 and $w2 only, plexus bgp listed $rows_without; labelled again: 3 sessions and $cp_cidr routed via $cp_ip"
pass "Metrics of peers no longer chosen are removed" "$cp /metrics: $series_without plexus_bgp_session_up series while unlabelled, the router's series at $series_back once labelled again"

# A session the router refuses: the agents speak as an AS it does not expect.
k -n kube-system set env ds/plexus-agent -c agent PLEXUS_BGP_ASN=64999 >/dev/null
k -n kube-system rollout status ds/plexus-agent --timeout=240s >/dev/null
refused_all() {
    "$cli" bgp -o json 2>/dev/null | python3 -c '
import json, sys
rows = json.load(sys.stdin)
sys.exit(not (len(rows) == 3 and all(r["state"] != "established" and "bad peer AS" in (r["last_error"] or "") for r in rows)))'
}
retry 90 refused_all || fail "A refused session is reported and the node stays Ready" "plexus bgp: $("$cli" bgp 2>&1)"
refused_text=$("$cli" bgp 2>&1) && fail "A refused session is reported and the node stays Ready" "plexus bgp exited 0 with refused sessions: $refused_text"
refused_error=$("$cli" bgp -o json | python3 -c 'import json, sys; print(json.load(sys.stdin)[0]["last_error"])')
up_refused=$(metric "$w1" "$session_up")
# The rollout restarted every agent; once the nodes are Ready again, they stay Ready while
# their sessions keep being refused and retried.
k wait --for=condition=Ready nodes --all --timeout=120s >/dev/null
ready_count() { k get nodes --no-headers | awk '$2 == "Ready"' | wc -l | tr -d ' '; }
samples=0
while [ "$samples" -lt 10 ]; do
    ready=$(ready_count)
    [ "$ready" = 3 ] || fail "A refused session is reported and the node stays Ready" "$ready of 3 nodes Ready $((samples * 3)) s after they were all Ready, with the sessions refused"
    samples=$((samples + 1))
    sleep 3
done
[ "$up_refused" = 0 ] || fail "BGP metrics are exposed" "$w1: $session_up $up_refused with the session refused"
pass "A refused session is reported and the node stays Ready" "PLEXUS_BGP_ASN=64999, which the router does not expect: plexus bgp shows 3 sessions not established with last error '$refused_error' and exits 1; $session_up on $w1 is 0; all 3 nodes Ready at 10 samples over 30 s while the sessions kept being refused"
[ "$up_before" = 1 ] || fail "BGP metrics are exposed" "$w1: $session_up $up_before with the session established"
pass "BGP metrics are exposed" "$w1 /metrics: $session_up $up_before while established, $up_refused while the router refuses the session"

k -n kube-system set env ds/plexus-agent -c agent PLEXUS_BGP_ASN- PLEXUS_BGP_PEERS- PLEXUS_BGP_SERVICE_IPS- >/dev/null
k -n kube-system rollout status ds/plexus-agent --timeout=240s >/dev/null
k wait --for=condition=Ready nodes --all --timeout=120s >/dev/null
bgp_on=false
k label node --all "$selector-" >/dev/null
bgp_labels=false
no_bgp=$("$cli" bgp) || fail "The CLI lists BGP sessions" "plexus bgp exited 1 without BGP: $no_bgp"
[ "$no_bgp" = "No agent speaks BGP." ] || fail "The CLI lists BGP sessions" "plexus bgp without BGP: $no_bgp"
pass "The CLI lists BGP sessions" "plexus bgp: 3 rows with $router_ip:179, AS 64512, established, announcing $announced, exit 0; with the sessions refused it showed their state and last error and exited 1; without BGP: '$no_bgp', exit 0"
docker rm -f "$router" >/dev/null
router_on=false

k delete namespace "$ns" "$other" --wait=false >/dev/null
echo "All $passed checks passed."
