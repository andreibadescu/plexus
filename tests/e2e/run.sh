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

k() { kubectl --context kind-plexus "$@"; }
pass() { passed=$((passed + 1)); echo "PASS | $1 | $2"; }
fail() { echo "FAIL | $1 | $2" >&2; exit 1; }

cleanup() {
    docker rm -f plexus-e2e-echo >/dev/null 2>&1 || true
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
plx_links() { docker exec "$1" ip -o link show | grep -c ': plx' || true; }
leased() { docker exec "$1" cat /var/lib/plexus/ipam.json | grep -q "\"ip\": \"$2\""; }
agents_gone() { [ -z "$(k -n kube-system get pods -l app.kubernetes.io/name=plexus-agent -o name)" ]; }
metric() { docker exec "$1" curl -sf "http://localhost:9965/metrics" | awk -v m="$2" '$1 == m { print $2 }'; }
# Every pod interface on the node is observed.
observed_all() { [ "$(metric "$1" plexus_flow_interfaces)" = "$(plx_links "$1")" ] && [ "$(metric "$1" plexus_flow_observer_up)" = 1 ]; }
# plexus observe table rows: TIME NODE DIRECTION SOURCE DESTINATION PROTO EVENT...
observe_to() { "$cli" observe "$ns" --protocol tcp --port "$2" --last 1000 2>/dev/null | awk -v dst="$1" 'NR > 1 && $5 == dst'; }
caps() { printf '[{"op":"replace","path":"/spec/template/spec/containers/0/securityContext/capabilities/add","value":%s}]' "$1"; }
restore_caps=$(caps '["NET_ADMIN","BPF"]')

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
k delete namespace "$ns" --ignore-not-found --wait=true >/dev/null
k create namespace "$ns" >/dev/null
pod server-a "$w1" '"netexec", "--http-port=8080"'
pod server-b "$w2" '"netexec", "--http-port=8080"'
pod client-a "$w1" '"pause"'
k apply -f - >/dev/null <<YAML
apiVersion: v1
kind: Service
metadata: {name: server-b, namespace: $ns}
spec:
  selector: {app: server-b}
  ports: [{port: 8080}]
YAML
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

echo "== Flows"
sb=$ns/server-b:8080
fetch client-a "http://$(pod_ip server-b):8080/hostname" >/dev/null
# The newest SYN client-a sent to server-b, and the same connection arriving on server-b's node.
syn_seen() {
    rows=$(observe_to "$sb" 8080)
    src=$(echo "$rows" | awk -v n="$w1" -v c="$ns/client-a:" '$2 == n && $3 == "egress" && index($4, c) == 1 && $7 == "SYN" { s = $4 } END { print s }')
    [ -n "$src" ] && echo "$rows" | awk -v n="$w2" -v s="$src" '$2 == n && $3 == "ingress" && $4 == s && $7 == "SYN" { ok = 1 } END { exit !ok }'
}
retry 20 syn_seen || fail "A connection between pods on different nodes is observed on both nodes" "rows to $sb: $(observe_to "$sb" 8080 | tail -5)"
pass "A connection between pods on different nodes is observed on both nodes" "$src -> $sb: SYN egress on $w1 and ingress on $w2"

fin_seen() {
    fin=$(observe_to "$sb" 8080 | awk -v n="$w1" -v s="$src" '$2 == n && $3 == "egress" && $4 == s && $7 ~ /^FIN/ && $8 ~ /^\([0-9]+$/ && $10 > 0 { print $7, $8, $9, $10, $11 }' | tail -1)
    [ -n "$fin" ]
}
retry 20 fin_seen || fail "The end of a connection is reported" "no FIN with counts for $src"
pass "The end of a connection is reported" "$src -> $sb on $w1: $fin"

"$cli" observe "$ns" --protocol tcp --follow > "$dir/follow.out" 2> "$dir/follow.err" &
follower=$!
following() { grep -q 'following flows on 3 nodes' "$dir/follow.err"; }
retry 30 following || fail "Following shows new flows" "never followed: $(cat "$dir/follow.err")"
fetch client-a "http://$(pod_ip server-a):8080/hostname" >/dev/null
followed() { awk -v c="$ns/client-a:" -v d="$ns/server-a:8080" 'index($4, c) == 1 && $5 == d && $7 == "SYN" { ok = 1 } END { exit !ok }' "$dir/follow.out"; }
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
# Direction and event of the flows observed on w1 from 192.0.2.1:PORT.
crafted() { "$cli" observe --port "$1" --last 1000 2>/dev/null | awk -v n="$w1" -v s="192.0.2.1:$1" 'NR > 1 && $2 == n && $4 == s { print $3, $7 }'; }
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

# Pause w1's agent so the ring buffer (about 5,400 events) overflows, then time the metric.
ms() { date +%s%3N; }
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
syn_after_restart() { observe_to "$sb" 8080 | awk -v n="$w2" '$2 == n && $3 == "ingress" && $7 == "SYN" { ok = 1 } END { exit !ok }'; }
retry 20 syn_after_restart || fail "A restarted agent observes existing pods" "no SYN to server-b on $w2 after the restart"
pass "A restarted agent observes existing pods" "$w2 observes all $(plx_links "$w2") pod interfaces again; a new connection to server-b was observed there"

caps_patched=true
k -n kube-system patch ds plexus-agent --type json -p "$(caps '["NET_ADMIN"]')" >/dev/null
k -n kube-system rollout status ds/plexus-agent --timeout=180s >/dev/null
k wait --for=condition=Ready nodes --all --timeout=60s >/dev/null || fail "An observer that cannot load leaves pod networking working" "a node is not Ready"
got=$(fetch client-a "http://$server_b:8080/hostname")
[ "$got" = server-b ] || fail "An observer that cannot load leaves pod networking working" "client-a -> server-b got '$got'"
unavailable() { [ "$(metric "$w1" plexus_flow_observer_up)" = 0 ]; }
retry 30 unavailable || fail "An observer that cannot load leaves pod networking working" "observer still up on $w1"
out=$("$cli" observe 2>&1) && fail "An observer that cannot load leaves pod networking working" "plexus observe exited 0: $out"
count=$(echo "$out" | grep -c 'the flow observer is unavailable' || true)
[ "$count" = 3 ] || fail "An observer that cannot load leaves pod networking working" "$count nodes unavailable: $out"
reason=$(echo "$out" | grep -m1 'unavailable' | sed 's/.*unavailable: //' | cut -c1-80)
k -n kube-system patch ds plexus-agent --type json -p "$restore_caps" >/dev/null
caps_patched=false
k -n kube-system rollout status ds/plexus-agent --timeout=180s >/dev/null
pass "An observer that cannot load leaves pod networking working" "without BPF: nodes Ready, client-a -> server-b answered; plexus observe exit 1, 3 nodes unavailable ($reason)"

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

k delete namespace "$ns" --wait=false >/dev/null
echo "All $passed checks passed."
