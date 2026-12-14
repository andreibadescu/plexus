//! The unix socket the CNI plugin talks to.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use plexus_api::{
    Attachment, ErrorKind, GATEWAY, Inventory, MAX_MESSAGE, NodeRoute, Request, Response, RouteSync,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Mutex;
use tracing::{info, warn};

use crate::ipam::Pool;
use crate::metrics::Metrics;
use crate::state;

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
        Ok(request) => handle(shared, request).await,
        Err(e) => error(ErrorKind::Invalid, format!("cannot decode request: {e}")),
    };
    stream.write_all(&serde_json::to_vec(&response)?).await?;
    stream.shutdown().await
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
    };
    let started = Instant::now();
    let response = answer(shared, request).await;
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
        _ => "ok",
    };
    shared.metrics.request(op, result, started.elapsed());
    observe_pool(shared, &*shared.pool.lock().await);
    response
}

/// Updates the pool gauges.
pub fn observe_pool(shared: &Shared, pool: &Pool) {
    shared.metrics.ipam_capacity.set(i64::from(pool.capacity()));
    shared
        .metrics
        .ipam_allocated
        .set(i64::try_from(pool.allocated()).unwrap_or(i64::MAX));
}

async fn answer(shared: &Shared, request: Request) -> Response {
    let mut pool = shared.pool.lock().await;
    match request {
        Request::Status => Response::Ready {
            pod_cidr: pool.cidr(),
        },
        Request::Lookup { attachment } => Response::Found {
            ip: pool.lookup(&attachment),
        },
        Request::Inventory => {
            let routes = shared.routes.lock().map_or_default(|r| r.clone());
            Response::Inventory(Box::new(Inventory {
                node: shared.about.node.clone(),
                version: env!("CARGO_PKG_VERSION").into(),
                pod_cidr: pool.cidr(),
                capacity: pool.capacity(),
                leases: pool.leases(),
                routes: routes.routes,
                last_sync: routes.last_sync,
                masquerade: shared.about.masquerade,
                mtu: shared.about.mtu,
            }))
        }
        Request::Allocate { attachment, pod } => {
            if let Some(problem) = invalid(&attachment) {
                return error(ErrorKind::Invalid, problem);
            }
            if let Some(ip) = pool.lookup(&attachment) {
                return Response::Allocated {
                    ip,
                    gateway: GATEWAY,
                };
            }
            let before = pool.clone();
            match pool.allocate(&attachment, &pod) {
                Ok(ip) => {
                    if let Err(response) = persist(shared, &mut pool, before) {
                        return response;
                    }
                    info!(%ip, namespace = %pod.namespace, pod = %pod.name, container = %attachment.container_id, "allocated");
                    Response::Allocated {
                        ip,
                        gateway: GATEWAY,
                    }
                }
                Err(e) => error(ErrorKind::Exhausted, e.to_string()),
            }
        }
        Request::Release { attachment } => {
            let before = pool.clone();
            if let Some(ip) = pool.release(&attachment) {
                if let Err(response) = persist(shared, &mut pool, before) {
                    return response;
                }
                info!(%ip, container = %attachment.container_id, "released");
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
            pool: Mutex::new(Pool::new(cidr.parse().unwrap())),
            state_file: dir.join("ipam.json"),
            metrics: Arc::new(Metrics::register(&mut Registry::default())),
            about: About {
                node: "n1".into(),
                masquerade: true,
                mtu: None,
            },
            routes: std::sync::Mutex::new(RouteState::default()),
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
    async fn allocate_saves_and_release_frees() {
        let s = shared("alloc", "10.244.1.0/24");
        let Response::Allocated { ip, gateway } = handle(&s, allocate("a")).await else {
            panic!("not allocated")
        };
        assert_eq!(gateway, GATEWAY);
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
            Response::Found { ip: None }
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
