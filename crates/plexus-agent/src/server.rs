//! The unix socket the CNI plugin talks to. The `plexus` CLI reaches it too, through
//! `plexus-agent inventory` and `plexus-agent observe` in the agent's container.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use plexus_api::{
    Attachment, ErrorKind, GATEWAY, GATEWAY6, Inventory, Lease, MAX_MESSAGE, NodeRoute,
    ObserveMessage, Request, Response, RouteSync,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{Mutex, mpsc, oneshot};
use tracing::{info, warn};

use crate::controller::AttachRequest;
use crate::flows::FlowLog;
use crate::ipam::Pool;
use crate::metrics::Metrics;
use crate::observer;
use crate::state;

/// How often a follower of flows gets an empty line when nothing happens, so idle streams stay
/// open and an `observe` process whose reader went away notices.
const KEEPALIVE: Duration = Duration::from_secs(15);

/// How long an `attach` request may take; the plugin waits 30 seconds for any answer.
const ATTACH_TIMEOUT: Duration = Duration::from_secs(25);

/// How long a flow client may take to accept one line before the agent ends its stream. The
/// socket buffer absorbs bursts, so a write waits only when the client has stopped reading.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// State shared by all connections.
#[derive(Debug)]
pub struct Shared {
    /// The node's address pool.
    pub pool: Mutex<Pool>,
    /// Where the pool is saved after every change.
    pub state_file: PathBuf,
    /// Where requests and pool usage are counted.
    pub metrics: Arc<Metrics>,
    /// What the agent reports about itself to the CLI.
    pub about: About,
    /// The routes as last synced, for the CLI.
    pub routes: std::sync::Mutex<RouteState>,
    /// The node's recent flows and their followers.
    pub flows: FlowLog,
    /// Whether the flow observer runs.
    pub observer: std::sync::Mutex<observer::State>,
    /// Whether the datapath runs with the policy maps written. Until then, with policy on,
    /// STATUS answers that the agent is not ready.
    pub datapath_ready: AtomicBool,
    /// Where `attach` requests go when policy is on.
    pub attach: Option<mpsc::Sender<AttachRequest>>,
    /// Whether the Service maps have been written from complete caches; true when plexus
    /// does not balance Services. Until then STATUS answers that the agent is not ready.
    pub services_ready: AtomicBool,
    /// The node interfaces the Service programs could not be attached to at the last sync.
    /// While there are any, STATUS answers that the agent is not ready.
    pub services_unattached: std::sync::Mutex<Vec<String>>,
}

impl Shared {
    /// Records the node interfaces without the Service programs.
    pub fn set_unattached(&self, interfaces: Vec<String>) {
        if let Ok(mut current) = self.services_unattached.lock() {
            *current = interfaces;
        }
    }

    /// The node interfaces without the Service programs, joined for a message, if any.
    fn unattached(&self) -> Option<String> {
        let current = self.services_unattached.lock().ok()?;
        (!current.is_empty()).then(|| current.join(", "))
    }

    /// Records the flow observer's state.
    pub fn set_observer(&self, state: observer::State) {
        if let Ok(mut current) = self.observer.lock() {
            *current = state;
        }
    }

    /// Whether the observer is on and has not failed.
    #[must_use]
    pub fn observing(&self) -> bool {
        self.observer
            .lock()
            .is_ok_and(|s| matches!(*s, observer::State::Starting | observer::State::Running))
    }

    /// Why flows cannot be served, or `None` while the observer runs.
    fn flow_problem(&self) -> Option<String> {
        self.observer.lock().map_or_else(
            |_| Some("the flow observer's state is unreadable".into()),
            |s| s.problem(),
        )
    }
}

/// The node's BGP speaker as the inventory shows it.
#[derive(Debug, Clone)]
pub struct Speaking {
    /// The AS the node speaks as.
    pub asn: u32,
    /// Its router ID.
    pub router_id: std::net::Ipv4Addr,
    /// The sessions, as their tasks report them.
    pub sessions: crate::bgp::Sessions,
}

/// Facts about the agent that don't change while it runs.
#[derive(Debug, Clone, Default)]
pub struct About {
    /// The node's name.
    pub node: String,
    /// Whether masquerade is on.
    pub masquerade: bool,
    /// The pod MTU, if set.
    pub mtu: Option<u32>,
    /// How pod traffic reaches other nodes.
    pub routing: plexus_api::Routing,
    /// The BGP speaker, when BGP is on.
    pub bgp: Option<Speaking>,
}

/// The routes to other nodes and the outcome of the last sync.
#[derive(Debug, Clone, Default)]
pub struct RouteState {
    /// The routes the agent wants.
    pub routes: Vec<NodeRoute>,
    /// The last sync.
    pub last_sync: Option<RouteSync>,
}

/// Accepts connections until the listener fails.
///
/// # Errors
///
/// Returns the accept error that stopped the loop.
pub async fn serve(listener: UnixListener, shared: Arc<Shared>) -> std::io::Result<()> {
    loop {
        let (stream, _) = listener.accept().await?;
        let shared = Arc::clone(&shared);
        tokio::spawn(async move {
            if let Err(e) = connection(stream, &shared).await {
                warn!(error = %e, "plugin connection failed");
            }
        });
    }
}

async fn connection(mut stream: UnixStream, shared: &Shared) -> std::io::Result<()> {
    let mut buf = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(10),
        (&mut stream).take(MAX_MESSAGE).read_to_end(&mut buf),
    )
    .await??;
    let response = match serde_json::from_slice::<Request>(&buf) {
        Ok(Request::Observe { follow }) => {
            shared.metrics.request("observe", "ok", Duration::ZERO);
            return observe(stream, shared, follow).await;
        }
        Ok(request) => handle(shared, request).await,
        Err(e) => error(ErrorKind::Invalid, format!("cannot decode request: {e}")),
    };
    stream.write_all(&serde_json::to_vec(&response)?).await?;
    stream.shutdown().await
}

/// Answers [`Request::Observe`] with [`ObserveMessage`] lines: the recent flows, or new flows
/// as they happen until the client goes away or stops reading for [`WRITE_TIMEOUT`].
async fn observe(stream: UnixStream, shared: &Shared, follow: bool) -> std::io::Result<()> {
    stream_flows(
        &mut FlowClient {
            stream,
            timeout: WRITE_TIMEOUT,
        },
        shared,
        follow,
    )
    .await
}

async fn stream_flows(
    client: &mut FlowClient,
    shared: &Shared,
    follow: bool,
) -> std::io::Result<()> {
    if let Some(message) = shared.flow_problem() {
        client.send(&ObserveMessage::Error { message }).await?;
        return client.stream.shutdown().await;
    }
    if !follow {
        for flow in shared.flows.recent() {
            client
                .send(&ObserveMessage::Flow(Box::new((*flow).clone())))
                .await?;
        }
        return client.stream.shutdown().await;
    }
    let mut live = shared.flows.follow();
    client.send(&ObserveMessage::Following).await?;
    let mut keepalive = tokio::time::interval(KEEPALIVE);
    keepalive.tick().await;
    loop {
        tokio::select! {
            flow = live.recv() => match flow {
                Ok(flow) => client.send(&ObserveMessage::Flow(Box::new((*flow).clone()))).await?,
                Err(RecvError::Lagged(count)) => client.send(&ObserveMessage::Lost { count }).await?,
                Err(RecvError::Closed) => return client.stream.shutdown().await,
            },
            _ = keepalive.tick() => client.write(b"\n").await?,
        }
    }
}

/// The connection of a flow client, whose every write has a deadline.
#[derive(Debug)]
struct FlowClient {
    stream: UnixStream,
    timeout: Duration,
}

impl FlowClient {
    async fn send(&mut self, message: &ObserveMessage) -> std::io::Result<()> {
        let mut line = serde_json::to_vec(message)?;
        line.push(b'\n');
        self.write(&line).await
    }

    /// Writes `bytes`, or fails with `TimedOut` if the client has not taken them in time.
    async fn write(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        tokio::time::timeout(self.timeout, self.stream.write_all(bytes))
            .await
            .map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!(
                        "the flow client took no data for {:?}; ending its stream",
                        self.timeout
                    ),
                )
            })?
    }
}

/// Answers one request and records it in the metrics.
pub async fn handle(shared: &Shared, request: Request) -> Response {
    let op = match &request {
        Request::Allocate { .. } => "allocate",
        Request::Release { .. } => "release",
        Request::Lookup { .. } => "lookup",
        Request::Status => "status",
        Request::Gc { .. } => "gc",
        Request::Inventory => "inventory",
        Request::Observe { .. } => "observe",
        Request::Attach { .. } => "attach",
    };
    let started = Instant::now();
    let response = match request {
        // Answered by the datapath, without holding the pool, which the datapath reads.
        Request::Attach { attachment } => attach(shared, attachment).await,
        request => answer(shared, request).await,
    };
    let result = match &response {
        Response::Error {
            kind: ErrorKind::Exhausted,
            ..
        } => "exhausted",
        Response::Error {
            kind: ErrorKind::Invalid,
            ..
        } => "invalid",
        Response::Error {
            kind: ErrorKind::Internal,
            ..
        } => "internal",
        Response::Error {
            kind: ErrorKind::Unavailable,
            ..
        } => "unavailable",
        _ => "ok",
    };
    shared.metrics.request(op, result, started.elapsed());
    observe_pool(shared, &*shared.pool.lock().await);
    response
}

/// Answers `attach`: with policy on, once the datapath has written the pod's rules and
/// attached its programs. Without policy, the observer attaches from link events.
async fn attach(shared: &Shared, attachment: Attachment) -> Response {
    let Some(sender) = &shared.attach else {
        return Response::Attached;
    };
    if let Some(problem) = invalid(&attachment) {
        return error(ErrorKind::Invalid, problem);
    }
    let (reply, answer) = oneshot::channel();
    if sender
        .send(AttachRequest { attachment, reply })
        .await
        .is_err()
    {
        return error(ErrorKind::Unavailable, "the datapath has stopped");
    }
    match tokio::time::timeout(ATTACH_TIMEOUT, answer).await {
        Ok(Ok(Ok(()))) => Response::Attached,
        Ok(Ok(Err(why))) => error(ErrorKind::Unavailable, why),
        Ok(Err(_)) => error(ErrorKind::Unavailable, "the datapath has stopped"),
        Err(_) => error(
            ErrorKind::Unavailable,
            "the datapath did not attach in time",
        ),
    }
}

/// Updates the pool gauges.
pub fn observe_pool(shared: &Shared, pool: &Pool) {
    shared.metrics.ipam_capacity.set(i64::from(pool.capacity()));
    shared
        .metrics
        .ipam_allocated
        .set(i64::try_from(pool.allocated()).unwrap_or(i64::MAX));
}

/// Answers STATUS: ready once policies and Services are in place on every interface.
fn status(shared: &Shared, pool: &Pool) -> Response {
    if shared.attach.is_some() && !shared.datapath_ready.load(Ordering::Acquire) {
        return error(
            ErrorKind::Unavailable,
            "the datapath is not ready: network policies are not in place yet",
        );
    }
    if !shared.services_ready.load(Ordering::Acquire) {
        return error(
            ErrorKind::Unavailable,
            "the datapath is not ready: Services are not in place yet",
        );
    }
    match shared.unattached() {
        Some(interfaces) => error(
            ErrorKind::Unavailable,
            format!(
                "the datapath is not ready: the Service programs are not attached to {interfaces}"
            ),
        ),
        None => Response::Ready {
            pod_cidr: pool.cidr(),
            pod_cidr6: pool.cidr6(),
        },
    }
}

async fn answer(shared: &Shared, request: Request) -> Response {
    let mut pool = shared.pool.lock().await;
    match request {
        Request::Status => status(shared, &pool),
        Request::Lookup { attachment } => {
            let lease = pool.lookup(&attachment);
            Response::Found {
                ip: lease.map(|l| l.ip),
                ip6: lease.and_then(|l| l.ip6),
            }
        }
        Request::Inventory => {
            let routes = shared.routes.lock().map_or_default(|r| r.clone());
            Response::Inventory(Box::new(Inventory {
                node: shared.about.node.clone(),
                version: env!("CARGO_PKG_VERSION").into(),
                pod_cidr: pool.cidr(),
                pod_cidr6: pool.cidr6(),
                capacity: pool.capacity(),
                leases: pool.leases(),
                routes: routes.routes,
                last_sync: routes.last_sync,
                masquerade: shared.about.masquerade,
                mtu: shared.about.mtu,
                routing: shared.about.routing,
                bgp: shared.about.bgp.as_ref().map(|b| plexus_api::Bgp {
                    asn: b.asn,
                    router_id: b.router_id,
                    sessions: b
                        .sessions
                        .lock()
                        .map_or_default(|s| s.values().cloned().collect()),
                }),
            }))
        }
        Request::Observe { .. } => error(
            ErrorKind::Invalid,
            "observe answers with a stream on its own connection",
        ),
        Request::Attach { .. } => error(ErrorKind::Internal, "attach is answered elsewhere"),
        Request::Allocate { attachment, pod } => {
            if let Some(problem) = invalid(&attachment) {
                return error(ErrorKind::Invalid, problem);
            }
            // Policies select pods by their labels: a pod the agent cannot find in the API
            // would run without them.
            if shared.attach.is_some() && (pod.namespace.is_empty() || pod.name.is_empty()) {
                return error(
                    ErrorKind::Invalid,
                    "network policy is on, and CNI_ARGS lacks K8S_POD_NAMESPACE or K8S_POD_NAME to find the pod's policies",
                );
            }
            if let Some(lease) = pool.lookup(&attachment) {
                return allocated(lease);
            }
            let before = pool.clone();
            match pool.allocate(&attachment, &pod) {
                Ok(lease) => {
                    if let Err(response) = persist(shared, &mut pool, before) {
                        return response;
                    }
                    info!(ip = %lease.ip, ip6 = ?lease.ip6, namespace = %pod.namespace, pod = %pod.name, container = %attachment.container_id, "allocated");
                    allocated(&lease)
                }
                Err(e) => error(ErrorKind::Exhausted, e.to_string()),
            }
        }
        Request::Release { attachment } => {
            let before = pool.clone();
            if let Some(lease) = pool.release(&attachment) {
                if let Err(response) = persist(shared, &mut pool, before) {
                    return response;
                }
                info!(ip = %lease.ip, ip6 = ?lease.ip6, container = %attachment.container_id, "released");
            }
            Response::Released
        }
        Request::Gc { valid } => {
            let valid: BTreeSet<Attachment> = valid.into_iter().collect();
            let before = pool.clone();
            let released = pool.retain(&valid);
            if !released.is_empty() {
                if let Err(response) = persist(shared, &mut pool, before) {
                    return response;
                }
                info!(
                    count = released.len(),
                    "garbage-collected stale attachments"
                );
            }
            Response::Collected { released }
        }
    }
}

/// The answer to an allocation: the lease's addresses and their gateways.
fn allocated(lease: &Lease) -> Response {
    Response::Allocated {
        ip: lease.ip,
        gateway: GATEWAY,
        ip6: lease.ip6,
        gateway6: lease.ip6.map(|_| GATEWAY6),
    }
}

fn invalid(attachment: &Attachment) -> Option<String> {
    if attachment.container_id.is_empty() {
        Some("empty container ID".into())
    } else if attachment.ifname.is_empty() || attachment.ifname.len() > 15 {
        Some(format!("invalid interface name {:?}", attachment.ifname))
    } else {
        None
    }
}

/// Saves the pool; on failure restores `before`, so memory never runs ahead of the disk.
fn persist(shared: &Shared, pool: &mut Pool, before: Pool) -> Result<(), Response> {
    state::save(&shared.state_file, pool).map_err(|e| {
        *pool = before;
        warn!(error = %e, file = %shared.state_file.display(), "cannot save IPAM state");
        error(ErrorKind::Internal, format!("cannot save IPAM state: {e}"))
    })
}

fn error(kind: ErrorKind, message: impl Into<String>) -> Response {
    Response::Error {
        kind,
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use plexus_api::PodRef;
    use prometheus_client::registry::Registry;

    fn shared(name: &str, cidr: &str) -> Shared {
        let dir = std::env::temp_dir().join(format!("plexus-server-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Shared {
            // "IPV4,IPV6" for a dual-stack node.
            pool: Mutex::new(match cidr.split_once(',') {
                Some((v4, v6)) => Pool::new(v4.parse().unwrap(), Some(v6.parse().unwrap())),
                None => Pool::new(cidr.parse().unwrap(), None),
            }),
            state_file: dir.join("ipam.json"),
            metrics: Arc::new(Metrics::register(&mut Registry::default())),
            about: About {
                node: "n1".into(),
                masquerade: true,
                mtu: None,
                routing: plexus_api::Routing::Native,
                bgp: None,
            },
            routes: std::sync::Mutex::new(RouteState::default()),
            flows: FlowLog::default(),
            observer: std::sync::Mutex::new(observer::State::Off),
            datapath_ready: AtomicBool::new(false),
            attach: None,
            services_ready: AtomicBool::new(true),
            services_unattached: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn att(id: &str) -> Attachment {
        Attachment {
            container_id: id.into(),
            ifname: "eth0".into(),
        }
    }

    fn allocate(id: &str) -> Request {
        Request::Allocate {
            attachment: att(id),
            pod: PodRef::default(),
        }
    }

    #[tokio::test]
    async fn dual_stack_answers_carry_both_families() {
        let s = shared("dual", "10.244.1.0/24,fd00:10:244:1::/64");
        let allocated = Response::Allocated {
            ip: "10.244.1.2".parse().unwrap(),
            gateway: GATEWAY,
            ip6: Some("fd00:10:244:1::2".parse().unwrap()),
            gateway6: Some(GATEWAY6),
        };
        assert_eq!(handle(&s, allocate("a")).await, allocated);
        assert_eq!(handle(&s, allocate("a")).await, allocated);
        let saved = std::fs::read_to_string(&s.state_file).unwrap();
        assert!(saved.contains("fd00:10:244:1::2"), "{saved}");
        assert_eq!(
            handle(
                &s,
                Request::Lookup {
                    attachment: att("a")
                }
            )
            .await,
            Response::Found {
                ip: Some("10.244.1.2".parse().unwrap()),
                ip6: Some("fd00:10:244:1::2".parse().unwrap()),
            }
        );
        assert_eq!(
            handle(&s, Request::Status).await,
            Response::Ready {
                pod_cidr: "10.244.1.0/24".parse().unwrap(),
                pod_cidr6: Some("fd00:10:244:1::/64".parse().unwrap()),
            }
        );
        let Response::Inventory(inventory) = handle(&s, Request::Inventory).await else {
            panic!("no inventory");
        };
        assert_eq!(
            inventory.pod_cidr6,
            Some("fd00:10:244:1::/64".parse().unwrap())
        );
        assert_eq!(
            inventory.leases[0].ip6,
            Some("fd00:10:244:1::2".parse().unwrap())
        );
        handle(
            &s,
            Request::Release {
                attachment: att("a"),
            },
        )
        .await;
        assert_eq!(
            handle(
                &s,
                Request::Lookup {
                    attachment: att("a")
                }
            )
            .await,
            Response::Found {
                ip: None,
                ip6: None
            }
        );
    }

    #[tokio::test]
    async fn allocate_saves_and_release_frees() {
        let s = shared("alloc", "10.244.1.0/24");
        let Response::Allocated {
            ip, gateway, ip6, ..
        } = handle(&s, allocate("a")).await
        else {
            panic!("not allocated")
        };
        assert_eq!(gateway, GATEWAY);
        assert_eq!(ip6, None);
        let saved = std::fs::read_to_string(&s.state_file).unwrap();
        assert!(saved.contains(&ip.to_string()));
        assert_eq!(
            handle(
                &s,
                Request::Release {
                    attachment: att("a")
                }
            )
            .await,
            Response::Released
        );
        assert_eq!(
            handle(
                &s,
                Request::Lookup {
                    attachment: att("a")
                }
            )
            .await,
            Response::Found {
                ip: None,
                ip6: None
            }
        );
        assert_eq!(
            handle(
                &s,
                Request::Release {
                    attachment: att("a")
                }
            )
            .await,
            Response::Released
        );
    }

    #[tokio::test]
    async fn an_add_without_the_pods_name_is_refused_with_policy_on() {
        let mut s = shared("unnamed", "10.244.1.0/24");
        let named = |id: &str| Request::Allocate {
            attachment: att(id),
            pod: PodRef {
                namespace: "ns".into(),
                name: "web".into(),
                uid: String::new(),
            },
        };
        // Policy off: the plugin may be run without Kubernetes.
        assert!(matches!(
            handle(&s, allocate("a")).await,
            Response::Allocated { .. }
        ));
        let (sender, _receiver) = mpsc::channel(1);
        s.attach = Some(sender);
        let unnamed = [
            allocate("b"),
            Request::Allocate {
                attachment: att("c"),
                pod: PodRef {
                    namespace: "ns".into(),
                    ..PodRef::default()
                },
            },
            Request::Allocate {
                attachment: att("d"),
                pod: PodRef {
                    name: "web".into(),
                    ..PodRef::default()
                },
            },
        ];
        for request in unnamed {
            let Response::Error { kind, message } = handle(&s, request).await else {
                panic!("allocated without the pod's name")
            };
            assert_eq!(kind, ErrorKind::Invalid);
            assert!(
                message.contains("K8S_POD_NAMESPACE or K8S_POD_NAME"),
                "{message}"
            );
        }
        let pool = s.pool.lock().await;
        assert_eq!(pool.allocated(), 1, "only the lease made with policy off");
        drop(pool);
        assert!(matches!(
            handle(&s, named("e")).await,
            Response::Allocated { .. }
        ));
    }

    #[tokio::test]
    async fn requests_and_pool_usage_are_counted() {
        let s = shared("metrics", "10.244.1.0/24");
        handle(&s, allocate("a")).await;
        handle(&s, Request::Status).await;
        assert_eq!(s.metrics.ipam_allocated.get(), 1);
        assert_eq!(s.metrics.ipam_capacity.get(), 253);
        let ok = |op: &str| crate::metrics::RequestLabels {
            op: op.into(),
            result: "ok".into(),
        };
        assert_eq!(s.metrics.requests.get_or_create(&ok("allocate")).get(), 1);
        assert_eq!(s.metrics.requests.get_or_create(&ok("status")).get(), 1);
    }

    #[tokio::test]
    async fn inventory_reports_leases_routes_and_settings() {
        let s = shared("inventory", "10.244.1.0/24");
        handle(&s, allocate("a")).await;
        *s.routes.lock().unwrap() = RouteState {
            routes: vec![NodeRoute {
                dst: "10.244.2.0/24".parse().unwrap(),
                via: "172.18.0.3".parse().unwrap(),
            }],
            last_sync: Some(RouteSync { ok: true, at: 7 }),
        };
        let Response::Inventory(inventory) = handle(&s, Request::Inventory).await else {
            panic!("no inventory")
        };
        assert_eq!(inventory.node, "n1");
        assert_eq!(inventory.capacity, 253);
        assert_eq!(inventory.leases.len(), 1);
        assert_eq!(inventory.routes.len(), 1);
        assert_eq!(inventory.last_sync, Some(RouteSync { ok: true, at: 7 }));
        assert!(inventory.masquerade);
    }

    fn sample_flow(time_ms: u64) -> plexus_api::Flow {
        let bytes = [
            7u32.to_ne_bytes().as_slice(),
            &[10, 244, 1, 5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            &[10, 244, 2, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            &40312u16.to_ne_bytes(),
            &8080u16.to_ne_bytes(),
            &1u64.to_ne_bytes(),
            &74u64.to_ne_bytes(),
            &[6, 0, 1, 0x02, 0, 0, 0, 4],
        ]
        .concat();
        let event = crate::flows::decode(&bytes).unwrap();
        crate::flows::flow(
            &event,
            "n1",
            "plx0",
            time_ms,
            &std::collections::HashMap::new(),
        )
    }

    /// Reads one line from the agent's stream.
    async fn line(reader: &mut tokio::io::BufReader<UnixStream>) -> String {
        use tokio::io::AsyncBufReadExt;
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        line
    }

    #[tokio::test]
    async fn a_turned_off_observer_says_so() {
        let s = Arc::new(shared("flows-off", "10.244.1.0/24"));
        let (agent, client) = UnixStream::pair().unwrap();
        let server = tokio::spawn({
            let s = Arc::clone(&s);
            async move { observe(agent, &s, true).await }
        });
        let mut reader = tokio::io::BufReader::new(client);
        let message: ObserveMessage = serde_json::from_str(&line(&mut reader).await).unwrap();
        let ObserveMessage::Error { message } = message else {
            panic!("expected an error, got {message:?}")
        };
        assert!(message.contains("the flow observer is off"), "{message}");
        server.await.unwrap().unwrap();
        assert_eq!(line(&mut reader).await, "", "the stream ends");
    }

    #[tokio::test]
    async fn recent_flows_and_new_flows_are_streamed() {
        let s = Arc::new(shared("flows", "10.244.1.0/24"));
        s.set_observer(observer::State::Running);
        s.flows.push(sample_flow(1));
        s.flows.push(sample_flow(2));
        let (agent, client) = UnixStream::pair().unwrap();
        observe(agent, &s, false).await.unwrap();
        let mut reader = tokio::io::BufReader::new(client);
        for want in [1, 2] {
            let message: ObserveMessage = serde_json::from_str(&line(&mut reader).await).unwrap();
            assert!(
                matches!(message, ObserveMessage::Flow(ref f) if f.time_ms == want),
                "{message:?}"
            );
        }
        assert_eq!(line(&mut reader).await, "");

        let (agent, client) = UnixStream::pair().unwrap();
        let follower = tokio::spawn({
            let s = Arc::clone(&s);
            async move { observe(agent, &s, true).await }
        });
        let mut reader = tokio::io::BufReader::new(client);
        let message: ObserveMessage = serde_json::from_str(&line(&mut reader).await).unwrap();
        assert_eq!(message, ObserveMessage::Following);
        s.flows.push(sample_flow(3));
        let message: ObserveMessage = serde_json::from_str(&line(&mut reader).await).unwrap();
        assert!(
            matches!(message, ObserveMessage::Flow(ref f) if f.time_ms == 3),
            "{message:?}"
        );
        drop(reader);
        s.flows.push(sample_flow(4));
        // Writing to a closed stream ends the follower.
        assert!(
            tokio::time::timeout(Duration::from_secs(5), follower)
                .await
                .unwrap()
                .unwrap()
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_stalled_follower_is_disconnected() {
        let s = Arc::new(shared("flows-stalled", "10.244.1.0/24"));
        s.set_observer(observer::State::Running);
        let follower = |stream, timeout| {
            let s = Arc::clone(&s);
            tokio::spawn(async move {
                stream_flows(&mut FlowClient { stream, timeout }, &s, true).await
            })
        };
        let (agent, client) = UnixStream::pair().unwrap();
        let stalled = follower(agent, Duration::from_millis(200));
        let mut stalled_reader = tokio::io::BufReader::new(client);
        let message: ObserveMessage =
            serde_json::from_str(&line(&mut stalled_reader).await).unwrap();
        assert_eq!(message, ObserveMessage::Following);
        let (agent, client) = UnixStream::pair().unwrap();
        let active = follower(agent, Duration::from_secs(5));
        let mut reader = tokio::io::BufReader::new(client);
        let message: ObserveMessage = serde_json::from_str(&line(&mut reader).await).unwrap();
        assert_eq!(message, ObserveMessage::Following);
        // The active follower keeps reading, until the flow with time 0 after the others.
        let reading = tokio::spawn(async move {
            let mut flows = 0;
            loop {
                let message: ObserveMessage =
                    serde_json::from_str(&line(&mut reader).await).unwrap();
                if let ObserveMessage::Flow(flow) = message {
                    if flow.time_ms == 0 {
                        return flows;
                    }
                    flows += 1;
                }
            }
        });
        // About a megabyte of lines, more than a socket buffer, to the follower that stopped.
        for time_ms in 1..=3000 {
            s.flows.push(sample_flow(time_ms));
        }
        let error = tokio::time::timeout(Duration::from_secs(5), stalled)
            .await
            .expect("the stalled follower ends")
            .unwrap()
            .expect_err("with an error");
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut, "{error}");
        s.flows.push(sample_flow(0));
        let flows = tokio::time::timeout(Duration::from_secs(5), reading)
            .await
            .expect("the active follower is still served")
            .unwrap();
        assert_eq!(flows, 3000);
        active.abort();
        drop(stalled_reader);
    }

    #[tokio::test]
    async fn exhausted_pool_is_reported() {
        let s = shared("full", "10.0.0.0/31");
        let response = handle(&s, allocate("a")).await;
        assert!(
            matches!(
                response,
                Response::Error {
                    kind: ErrorKind::Exhausted,
                    ..
                }
            ),
            "{response:?}"
        );
    }

    #[tokio::test]
    async fn failed_save_rolls_back() {
        let mut s = shared("rollback", "10.244.1.0/24");
        s.state_file = PathBuf::from("/nonexistent/dir/ipam.json");
        let response = handle(&s, allocate("a")).await;
        assert!(
            matches!(
                response,
                Response::Error {
                    kind: ErrorKind::Internal,
                    ..
                }
            ),
            "{response:?}"
        );
        assert_eq!(s.pool.lock().await.leases().len(), 0);
    }

    #[tokio::test]
    async fn status_waits_for_the_service_maps() {
        let s = shared("services", "10.244.1.0/24");
        s.services_ready.store(false, Ordering::Release);
        match handle(&s, Request::Status).await {
            Response::Error {
                kind: ErrorKind::Unavailable,
                message,
            } => assert!(message.contains("Services"), "{message}"),
            other => panic!("expected Unavailable, got {other:?}"),
        }
        s.services_ready.store(true, Ordering::Release);
        assert!(matches!(
            handle(&s, Request::Status).await,
            Response::Ready { .. }
        ));
    }

    #[tokio::test]
    async fn status_names_interfaces_without_the_service_programs() {
        let s = shared("unattached", "10.244.1.0/24");
        s.set_unattached(vec!["eth1".into(), "eth2".into()]);
        match handle(&s, Request::Status).await {
            Response::Error {
                kind: ErrorKind::Unavailable,
                message,
            } => assert!(message.contains("eth1, eth2"), "{message}"),
            other => panic!("expected Unavailable, got {other:?}"),
        }
        s.set_unattached(Vec::new());
        assert!(matches!(
            handle(&s, Request::Status).await,
            Response::Ready { .. }
        ));
    }

    #[tokio::test]
    async fn status_and_attach_wait_for_the_datapath() {
        let (sender, mut requests) = mpsc::channel(4);
        let mut s = shared("datapath", "10.244.1.0/24");
        s.attach = Some(sender);
        let s = Arc::new(s);
        let unavailable = |r: &Response| {
            matches!(
                r,
                Response::Error {
                    kind: ErrorKind::Unavailable,
                    ..
                }
            )
        };
        let status = handle(&s, Request::Status).await;
        assert!(unavailable(&status), "{status:?}");
        let datapath = tokio::spawn(async move {
            let first = requests.recv().await.unwrap();
            assert_eq!(first.attachment, att("c1"));
            first.reply.send(Err("not yet".into())).unwrap();
            let second = requests.recv().await.unwrap();
            second.reply.send(Ok(())).unwrap();
        });
        let refused = handle(
            &s,
            Request::Attach {
                attachment: att("c1"),
            },
        )
        .await;
        assert!(unavailable(&refused), "{refused:?}");
        let attached = handle(
            &s,
            Request::Attach {
                attachment: att("c1"),
            },
        )
        .await;
        assert_eq!(attached, Response::Attached);
        datapath.await.unwrap();
        s.datapath_ready.store(true, Ordering::Release);
        assert!(matches!(
            handle(&s, Request::Status).await,
            Response::Ready { .. }
        ));
        // Without policy, attach needs no datapath.
        let plain = shared("plain", "10.244.1.0/24");
        assert_eq!(
            handle(
                &plain,
                Request::Attach {
                    attachment: att("c2")
                }
            )
            .await,
            Response::Attached
        );
    }

    #[tokio::test]
    async fn invalid_attachment_is_refused() {
        let s = shared("invalid", "10.244.1.0/24");
        let response = handle(&s, allocate("")).await;
        assert!(
            matches!(
                response,
                Response::Error {
                    kind: ErrorKind::Invalid,
                    ..
                }
            ),
            "{response:?}"
        );
    }

    #[tokio::test]
    async fn gc_releases_unlisted_attachments() {
        let s = shared("gc", "10.244.1.0/24");
        handle(&s, allocate("a")).await;
        handle(&s, allocate("b")).await;
        let response = handle(
            &s,
            Request::Gc {
                valid: vec![att("b")],
            },
        )
        .await;
        assert_eq!(
            response,
            Response::Collected {
                released: vec![att("a")]
            }
        );
    }
}
