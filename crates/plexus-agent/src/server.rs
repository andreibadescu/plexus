//! The unix socket the CNI plugin talks to.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use plexus_api::{Attachment, ErrorKind, GATEWAY, MAX_MESSAGE, Request, Response};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Mutex;
use tracing::{info, warn};

use crate::ipam::Pool;
use crate::state;

/// State shared by all connections.
#[derive(Debug)]
pub struct Shared {
    /// The node's address pool.
    pub pool: Mutex<Pool>,
    /// Where the pool is saved after every change.
    pub state_file: PathBuf,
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

/// Answers one request.
pub async fn handle(shared: &Shared, request: Request) -> Response {
    let mut pool = shared.pool.lock().await;
    match request {
        Request::Status => Response::Ready {
            pod_cidr: pool.cidr(),
        },
        Request::Lookup { attachment } => Response::Found {
            ip: pool.lookup(&attachment),
        },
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

    fn shared(name: &str, cidr: &str) -> Shared {
        let dir = std::env::temp_dir().join(format!("plexus-server-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Shared {
            pool: Mutex::new(Pool::new(cidr.parse().unwrap())),
            state_file: dir.join("ipam.json"),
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
